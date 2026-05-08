//! SELECT SQL generation.

use crate::ast::*;
use crate::transpiler::conditions::{
    ConditionToSql, read_only_subquery_sql, resolve_known_col_syntax, slice_bounds_sql,
    subscript_sql,
};
use crate::transpiler::dialect::Dialect;
use crate::transpiler::identifier::{
    render_table_reference, table_reference_base, table_reference_sql_qualifier,
};
use crate::transpiler::traits::SqlGenerator;

/// Generate SELECT SQL from a QAIL command, including CTEs, joins, filtering, grouping, and ordering.
pub fn build_select(cmd: &Qail, dialect: Dialect) -> String {
    build_select_with_columns(cmd, dialect, &cmd.columns)
}

pub(crate) fn build_select_with_columns(cmd: &Qail, dialect: Dialect, columns: &[Expr]) -> String {
    build_select_inner(cmd, dialect, columns, true)
}

pub(super) fn build_select_without_cte_prefix(cmd: &Qail, dialect: Dialect) -> String {
    build_select_inner(cmd, dialect, &cmd.columns, false)
}

fn build_select_inner(
    cmd: &Qail,
    dialect: Dialect,
    columns: &[Expr],
    include_ctes: bool,
) -> String {
    if !cmd.conflict_update_scope.is_empty() {
        return crate::transpiler::INVALID_INSERT_SCOPE_SQL.to_string();
    }
    let generator = dialect.generator();

    // CTE prefix: WITH cte1 AS (...), cte2 AS (...)
    let cte_prefix = if include_ctes && !cmd.ctes.is_empty() {
        let has_recursive = cmd.ctes.iter().any(|c| c.recursive);
        let cte_parts: Vec<String> = cmd
            .ctes
            .iter()
            .map(|cte| super::cte::build_single_cte(cte, dialect))
            .collect();
        if has_recursive {
            format!("WITH RECURSIVE {} ", cte_parts.join(", "))
        } else {
            format!("WITH {} ", cte_parts.join(", "))
        }
    } else {
        String::new()
    };

    let mut sql = if !cmd.distinct_on.is_empty() {
        let exprs: Vec<String> = cmd
            .distinct_on
            .iter()
            .map(|e| render_expr_for_orderby(e, generator.as_ref(), cmd))
            .collect();
        format!("{}SELECT DISTINCT ON ({}) ", cte_prefix, exprs.join(", "))
    } else if cmd.distinct {
        format!("{}SELECT DISTINCT ", cte_prefix)
    } else {
        format!("{}SELECT ", cte_prefix)
    };

    if columns.is_empty() {
        sql.push('*');
    } else {
        let cols: Vec<String> = columns
            .iter()
            .map(|c| {
                match c {
                    Expr::Star => "*".to_string(),
                    Expr::Named(name) => render_named_reference(name, generator.as_ref(), cmd),
                    Expr::Aliased { name, alias } => format!(
                        "{} AS {}",
                        render_named_reference(name, generator.as_ref(), cmd),
                        generator.quote_identifier(alias)
                    ),
                    Expr::Case {
                        when_clauses,
                        else_value,
                        alias,
                    } => {
                        let mut case_sql = String::from("CASE");
                        for (cond, val) in when_clauses {
                            case_sql.push_str(&format!(
                                " WHEN {} THEN {}",
                                cond.to_sql(generator.as_ref(), Some(cmd)),
                                render_expr_for_orderby(val, generator.as_ref(), cmd)
                            ));
                        }
                        if let Some(e) = else_value {
                            case_sql.push_str(&format!(
                                " ELSE {}",
                                render_expr_for_orderby(e, generator.as_ref(), cmd)
                            ));
                        }
                        case_sql.push_str(" END");
                        if let Some(a) = alias {
                            format!("{} AS {}", case_sql, generator.quote_identifier(a))
                        } else {
                            case_sql
                        }
                    }
                    Expr::JsonAccess {
                        column,
                        path_segments,
                        alias,
                    } => {
                        let expr = render_json_access(column, path_segments, generator.as_ref());
                        if let Some(a) = alias {
                            format!("{} AS {}", expr, generator.quote_identifier(a))
                        } else {
                            expr
                        }
                    }
                    Expr::FunctionCall { name, args, alias } => {
                        if name.eq_ignore_ascii_case("case") {
                            // case(when_cond, then_val, else_val) -> CASE WHEN ... THEN ... ELSE ... END
                            if args.len() >= 3 {
                                let cond_str = args[0].to_string();
                                let then_str = args[1].to_string();
                                let else_str = args[2].to_string();

                                // Arg 0: WHEN condition (Raw preferred)
                                let cond_sql =
                                    if cond_str.starts_with('{') && cond_str.ends_with('}') {
                                        cond_str[1..cond_str.len() - 1].to_string()
                                    } else {
                                        cond_str
                                    };

                                // Arg 1: THEN value (Quoted unless raw)
                                let then_sql =
                                    if then_str.starts_with('{') && then_str.ends_with('}') {
                                        then_str[1..then_str.len() - 1].to_string()
                                    } else {
                                        generator.quote_identifier(&then_str)
                                    };

                                // Arg 2: ELSE value (Quoted unless raw)
                                let else_sql =
                                    if else_str.starts_with('{') && else_str.ends_with('}') {
                                        else_str[1..else_str.len() - 1].to_string()
                                    } else {
                                        generator.quote_identifier(&else_str)
                                    };

                                let expr = format!(
                                    "CASE WHEN {} THEN {} ELSE {} END",
                                    cond_sql, then_sql, else_sql
                                );
                                if let Some(a) = alias {
                                    format!("{} AS {}", expr, generator.quote_identifier(a))
                                } else {
                                    expr
                                }
                            } else {
                                // Invalid case call, fallback to standard function
                                let args_sql: Vec<String> =
                                    args.iter().map(|a| a.to_string()).collect();
                                let expr = format!("CASE({})", args_sql.join(", "));
                                if let Some(a) = alias {
                                    format!("{} AS {}", expr, generator.quote_identifier(a))
                                } else {
                                    expr
                                }
                            }
                        } else {
                            // Standard Function - transpile each arg expression
                            let Some(function) = render_function_name(name) else {
                                return "/* ERROR: Invalid function name */".to_string();
                            };
                            let args_sql = crate::transpiler::render_function_args(
                                args,
                                generator.as_ref(),
                                |a| {
                                    let arg_str = a.to_string();
                                    if arg_str.starts_with('{') && arg_str.ends_with('}') {
                                        // Raw SQL block: {content} -> content
                                        arg_str[1..arg_str.len() - 1].to_string()
                                    } else {
                                        // For expressions (especially binary), don't quote
                                        match a {
                                            Expr::Named(n) => {
                                                // Don't quote if already quoted, is a param, or is numeric
                                                render_named_expression(n, generator.as_ref(), cmd)
                                            }
                                            Expr::Star => "*".to_string(),
                                            _ => {
                                                render_expr_for_orderby(a, generator.as_ref(), cmd)
                                            }
                                        }
                                    }
                                },
                            );
                            let args_sql = match args_sql {
                                Ok(args_sql) => args_sql,
                                Err(error) => return error,
                            };
                            let expr = format!("{}({})", function, args_sql);
                            if let Some(a) = alias {
                                format!("{} AS {}", expr, generator.quote_identifier(a))
                            } else {
                                expr
                            }
                        }
                    }
                    Expr::Aggregate { alias, .. } => {
                        // Render aggregate function: COUNT(*), COUNT(DISTINCT col), SUM(col), etc.
                        let expr = render_aggregate(c, generator.as_ref(), cmd);

                        if let Some(a) = alias {
                            format!("{} AS {}", expr, generator.quote_identifier(a))
                        } else {
                            expr
                        }
                    }
                    Expr::Cast {
                        expr,
                        target_type,
                        alias,
                    } => {
                        let Some(target_type) = checked_sql_type_fragment(target_type) else {
                            return "/* ERROR: Invalid cast target type */".to_string();
                        };
                        let cast_expr = format!(
                            "{}::{}",
                            render_expr_for_orderby(expr, generator.as_ref(), cmd),
                            target_type
                        );
                        if let Some(a) = alias {
                            format!("{} AS {}", cast_expr, generator.quote_identifier(a))
                        } else {
                            cast_expr
                        }
                    }
                    Expr::Collate {
                        expr,
                        collation,
                        alias,
                    } => {
                        let expr = render_expr_for_orderby(expr, generator.as_ref(), cmd);
                        let collation = render_qualified_identifier(collation, generator.as_ref());
                        let collate_expr = format!("{expr} COLLATE {collation}");
                        if let Some(a) = alias {
                            format!("{} AS {}", collate_expr, generator.quote_identifier(a))
                        } else {
                            collate_expr
                        }
                    }
                    Expr::FieldAccess { expr, field, alias } => {
                        let field_expr = format!(
                            "({}).{}",
                            render_expr_for_orderby(expr, generator.as_ref(), cmd),
                            render_qualified_identifier(field, generator.as_ref())
                        );
                        if let Some(a) = alias {
                            format!("{} AS {}", field_expr, generator.quote_identifier(a))
                        } else {
                            field_expr
                        }
                    }
                    Expr::Binary { alias, .. }
                    | Expr::SpecialFunction { alias, .. }
                    | Expr::ArrayConstructor { alias, .. }
                    | Expr::RowConstructor { alias, .. }
                    | Expr::Subscript { alias, .. }
                    | Expr::ArraySlice { alias, .. } => append_alias(
                        render_expr_for_orderby(c, generator.as_ref(), cmd),
                        alias,
                        generator.as_ref(),
                    ),
                    Expr::Literal(value) => {
                        render_value_for_expression(value, generator.as_ref(), cmd)
                    }
                    Expr::FunctionArg { .. } => {
                        crate::transpiler::MISPLACED_FUNCTION_ARG_SQL.to_string()
                    }
                    Expr::Subquery { query, alias } => append_alias(
                        format!("({})", read_only_subquery_sql(query)),
                        alias,
                        generator.as_ref(),
                    ),
                    Expr::Exists {
                        query,
                        negated,
                        alias,
                    } => {
                        let exists_sql = if *negated {
                            format!("NOT EXISTS ({})", read_only_subquery_sql(query))
                        } else {
                            format!("EXISTS ({})", read_only_subquery_sql(query))
                        };
                        append_alias(exists_sql, alias, generator.as_ref())
                    }
                    Expr::Window {
                        name,
                        func,
                        params,
                        filter,
                        partition,
                        order,
                        frame,
                    } => {
                        // Window function: FUNC(args) OVER (PARTITION BY x ORDER BY y) AS alias
                        let params_str = if params.is_empty() {
                            String::new()
                        } else {
                            params
                                .iter()
                                .map(|v| render_expr_for_orderby(v, generator.as_ref(), cmd))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        let Some(function) = render_function_name(func) else {
                            return "/* ERROR: Invalid window function name */".to_string();
                        };

                        let mut over_clause = String::from("OVER (");
                        if !partition.is_empty() {
                            over_clause.push_str("PARTITION BY ");
                            let quoted_partition: Vec<String> = partition
                                .iter()
                                .map(|p| render_named_reference(p, generator.as_ref(), cmd))
                                .collect();
                            over_clause.push_str(&quoted_partition.join(", "));
                            if !order.is_empty() {
                                over_clause.push(' ');
                            }
                        }
                        if !order.is_empty() {
                            over_clause.push_str("ORDER BY ");
                            let order_parts: Vec<String> = order
                                .iter()
                                .map(|cage| {
                                    let col_str = if let Some(cond) = cage.conditions.first() {
                                        match &cond.left {
                                            Expr::Named(n) => {
                                                render_named_reference(n, generator.as_ref(), cmd)
                                            }
                                            expr => render_expr_for_orderby(
                                                expr,
                                                generator.as_ref(),
                                                cmd,
                                            ),
                                        }
                                    } else {
                                        return String::new();
