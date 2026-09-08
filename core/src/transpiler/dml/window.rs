//! Window Function SQL generation.

use super::select::aggregate_filter_sql;
use crate::ast::*;
use crate::transpiler::SqlGenerator;
use crate::transpiler::conditions::{ConditionToSql, slice_bounds_sql, subscript_sql};
use crate::transpiler::dialect::Dialect;
use crate::transpiler::identifier::render_table_reference;

/// Generate Window Function SQL (Pillar 8).
pub fn build_window(cmd: &Qail, dialect: Dialect) -> String {
    let generator = dialect.generator();
    let mut sql = String::from("SELECT ");

    let cols: Vec<String> = cmd
        .columns
        .iter()
        .map(|c| match c {
            Expr::Window {
                name,
                func,
                params,
                filter,
                partition,
                order,
                frame,
            } => {
                let params_str = if params.is_empty() {
                    String::new()
                } else {
                    params
                        .iter()
                        .map(|v| render_window_expr(v, generator.as_ref(), cmd))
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
                        .map(|p| generator.quote_identifier(p))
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
                                    Expr::Named(name) => generator.quote_identifier(name),
                                    expr => render_window_expr(expr, generator.as_ref(), cmd),
                                }
                            } else {
                                return String::new();
                            };

                            match &cage.kind {
                                CageKind::Sort(SortOrder::Asc) => format!("{} ASC", col_str),
                                CageKind::Sort(SortOrder::Desc) => format!("{} DESC", col_str),
                                CageKind::Sort(SortOrder::AscNullsFirst) => {
                                    format!("{} ASC NULLS FIRST", col_str)
                                }
                                CageKind::Sort(SortOrder::AscNullsLast) => {
                                    format!("{} ASC NULLS LAST", col_str)
                                }
                                CageKind::Sort(SortOrder::DescNullsFirst) => {
                                    format!("{} DESC NULLS FIRST", col_str)
                                }
                                CageKind::Sort(SortOrder::DescNullsLast) => {
                                    format!("{} DESC NULLS LAST", col_str)
                                }
                                _ => String::new(),
                            }
                        })
                        .filter(|s| !s.is_empty())
                        .collect();
                    over_clause.push_str(&order_parts.join(", "));
                }

                if let Some(fr) = frame {
                    over_clause.push(' ');
                    match fr.to_sql() {
                        Ok(frame_sql) => over_clause.push_str(&frame_sql),
                        Err(reason) => return format!("/* ERROR: {reason} */"),
                    }
                }

                over_clause.push(')');

                format!(
                    "{}({}){} {} AS {}",
                    function,
                    params_str,
                    aggregate_filter_sql(filter, generator.as_ref(), cmd),
                    over_clause,
                    generator.quote_identifier(name)
                )
            }
            _ => render_window_expr(c, generator.as_ref(), cmd),
        })
        .collect();

    sql.push_str(&cols.join(", "));
    sql.push_str(" FROM ");
    sql.push_str(&render_table_reference(&cmd.table, generator.as_ref()));

    let mut where_groups: Vec<String> = Vec::new();
    for cage in &cmd.cages {
        if let CageKind::Filter = cage.kind
            && !cage.conditions.is_empty()
        {
            let joiner = match cage.logical_op {
                LogicalOp::And => " AND ",
                LogicalOp::Or => " OR ",
            };
            let conditions: Vec<String> = cage
                .conditions
                .iter()
                .map(|c| c.to_sql(generator.as_ref(), Some(cmd)))
                .collect();
            let group = conditions.join(joiner);
            if cage.logical_op == LogicalOp::Or && cage.conditions.len() > 1 {
                where_groups.push(format!("({})", group));
            } else {
                where_groups.push(group);
            }
        }
    }

    if !where_groups.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&where_groups.join(" AND "));
    }

    sql
}

fn render_window_expr(expr: &Expr, generator: &dyn SqlGenerator, cmd: &Qail) -> String {
    match expr {
        Expr::Star => "*".to_string(),
        Expr::Named(name) => render_named_expr(name, generator),
        Expr::Aliased { name, alias } => {
            format!(
                "{} AS {}",
                render_named_expr(name, generator),
                generator.quote_identifier(alias)
            )
        }
        Expr::Literal(value) => value.to_string(),
        Expr::Case {
            when_clauses,
            else_value,
            ..
        } => {
            let mut case_sql = String::from("CASE");
            for (cond, val) in when_clauses {
                case_sql.push_str(&format!(
                    " WHEN {} THEN {}",
                    cond.to_sql(generator, Some(cmd)),
                    render_window_expr(val, generator, cmd)
                ));
            }
            if let Some(value) = else_value {
                case_sql.push_str(&format!(
                    " ELSE {}",
                    render_window_expr(value, generator, cmd)
                ));
            }
            case_sql.push_str(" END");
            case_sql
        }
        Expr::Binary {
            left, op, right, ..
        } => {
            let left_sql = render_window_expr(left, generator, cmd);
            let right_sql = render_window_expr(right, generator, cmd);
            match op {
                op if op.is_postfix() => format!("({left_sql} {op})"),
                _ => op.infix_sql(&left_sql, &right_sql),
            }
        }
        Expr::FunctionCall { name, args, .. } => {
            let Some(function) = render_function_name(name) else {
                return "/* ERROR: Invalid function name */".to_string();
            };
            match crate::transpiler::render_function_args(args, generator, |arg| {
                render_window_expr(arg, generator, cmd)
            }) {
                Ok(args) => format!("{function}({args})"),
                Err(error) => error,
            }
        }
        Expr::FunctionArg { .. } => crate::transpiler::MISPLACED_FUNCTION_ARG_SQL.to_string(),
        Expr::Cast {
            expr, target_type, ..
        } => {
            let Some(target_type) = checked_sql_type_fragment(target_type) else {
                return "/* ERROR: Invalid cast target type */".to_string();
            };
            format!(
                "{}::{}",
                render_window_expr(expr, generator, cmd),
                target_type
            )
        }
        Expr::JsonAccess {
            column,
            path_segments,
            ..
        } => render_json_access(column, path_segments, generator),
        Expr::Collate {
            expr, collation, ..
        } => format!(
            "{} COLLATE {}",
            render_window_expr(expr, generator, cmd),
            render_qualified_identifier(collation, generator)
        ),
