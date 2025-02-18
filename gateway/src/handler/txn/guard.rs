use crate::middleware::ApiError;
use qail_core::ast::{Condition, Expr, MergeAction, MergeSource, Qail, Value};

fn reject_value_subqueries(value: &Value) -> Result<(), ApiError> {
    match value {
        Value::Array(values) => {
            for value in values {
                reject_value_subqueries(value)?;
            }
        }
        Value::Subquery(query) => reject_ddl_in_transaction(query)?,
        Value::Expr(expr) => reject_expr_subqueries(expr)?,
        _ => {}
    }
    Ok(())
}

fn reject_condition_subqueries(condition: &Condition) -> Result<(), ApiError> {
    reject_expr_subqueries(&condition.left)?;
    reject_value_subqueries(&condition.value)
}

fn reject_expr_subqueries(expr: &Expr) -> Result<(), ApiError> {
    match expr {
        Expr::Aggregate {
            filter,
            args,
            order_by,
            within_group,
            ..
        } => {
            for expr in args {
                reject_expr_subqueries(expr)?;
            }
            for condition in filter.iter().flatten() {
                reject_condition_subqueries(condition)?;
            }
            for cage in order_by.iter().chain(within_group) {
                for condition in &cage.conditions {
                    reject_condition_subqueries(condition)?;
                }
            }
        }
        Expr::Cast { expr, .. } | Expr::Mod { col: expr, .. } | Expr::Collate { expr, .. } => {
            reject_expr_subqueries(expr)?;
        }
        Expr::Window {
            params,
            filter,
            order,
            ..
        } => {
            for expr in params {
                reject_expr_subqueries(expr)?;
            }
            for condition in filter.iter().flatten() {
                reject_condition_subqueries(condition)?;
            }
            for cage in order {
                for condition in &cage.conditions {
                    reject_condition_subqueries(condition)?;
                }
            }
        }
        Expr::Case {
            when_clauses,
            else_value,
            ..
        } => {
            for (condition, then_expr) in when_clauses {
                reject_condition_subqueries(condition)?;
                reject_expr_subqueries(then_expr)?;
            }
            if let Some(expr) = else_value {
                reject_expr_subqueries(expr)?;
            }
        }
        Expr::FunctionCall { args, .. } => {
            for expr in args {
                reject_expr_subqueries(expr)?;
            }
        }
        Expr::SpecialFunction { args, .. } => {
            for (_, expr) in args {
                reject_expr_subqueries(expr)?;
            }
        }
        Expr::Binary { left, right, .. } => {
            reject_expr_subqueries(left)?;
            reject_expr_subqueries(right)?;
        }
        Expr::Literal(value) => reject_value_subqueries(value)?,
        Expr::ArrayConstructor { elements, .. } | Expr::RowConstructor { elements, .. } => {
            for expr in elements {
                reject_expr_subqueries(expr)?;
            }
        }
        Expr::Subscript { expr, index, .. } => {
            reject_expr_subqueries(expr)?;
            reject_expr_subqueries(index)?;
        }
        Expr::ArraySlice {
            expr, lower, upper, ..
        } => {
            reject_expr_subqueries(expr)?;
            for bound in [lower, upper].into_iter().flatten() {
                reject_expr_subqueries(bound)?;
            }
        }
        Expr::FieldAccess { expr, .. } | Expr::FunctionArg { value: expr, .. } => {
            reject_expr_subqueries(expr)?
        }
        Expr::Subquery { query, .. } | Expr::Exists { query, .. } => {
            reject_ddl_in_transaction(query)?;
        }
        Expr::Star
        | Expr::Named(_)
        | Expr::Aliased { .. }
        | Expr::Def { .. }
        | Expr::JsonAccess { .. }
        | Expr::Default => {}
    }
    Ok(())
}

fn reject_embedded_subqueries(cmd: &Qail) -> Result<(), ApiError> {
    for expr in &cmd.columns {
        reject_expr_subqueries(expr)?;
    }
    for expr in &cmd.distinct_on {
        reject_expr_subqueries(expr)?;
    }
    if let Some(returning) = &cmd.returning {
