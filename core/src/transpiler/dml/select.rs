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
