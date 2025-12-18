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
