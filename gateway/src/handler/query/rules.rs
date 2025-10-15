use super::*;
use qail_core::ast::{Condition, Expr, MergeAction, MergeSource, Value};

fn for_each_value_subquery(value: &Value, visit: &mut impl FnMut(&qail_core::ast::Qail)) {
    match value {
        Value::Array(values) => {
            for value in values {
                for_each_value_subquery(value, visit);
            }
        }
        Value::Subquery(query) => visit(query),
        Value::Expr(expr) => for_each_expr_subquery(expr, visit),
        _ => {}
    }
}

fn for_each_condition_subquery(
    condition: &Condition,
    visit: &mut impl FnMut(&qail_core::ast::Qail),
) {
    for_each_expr_subquery(&condition.left, visit);
    for_each_value_subquery(&condition.value, visit);
}

fn for_each_expr_subquery(expr: &Expr, visit: &mut impl FnMut(&qail_core::ast::Qail)) {
    match expr {
        Expr::Aggregate {
            filter,
            args,
            order_by,
            within_group,
            ..
        } => {
            for expr in args {
                for_each_expr_subquery(expr, visit);
            }
            for condition in filter.iter().flatten() {
                for_each_condition_subquery(condition, visit);
            }
            for cage in order_by.iter().chain(within_group) {
                for condition in &cage.conditions {
                    for_each_condition_subquery(condition, visit);
                }
            }
        }
        Expr::Cast { expr, .. } | Expr::Mod { col: expr, .. } | Expr::Collate { expr, .. } => {
            for_each_expr_subquery(expr, visit);
        }
        Expr::Window {
            params,
            filter,
            order,
            ..
        } => {
            for expr in params {
                for_each_expr_subquery(expr, visit);
            }
            for condition in filter.iter().flatten() {
                for_each_condition_subquery(condition, visit);
            }
            for cage in order {
                for condition in &cage.conditions {
                    for_each_condition_subquery(condition, visit);
                }
            }
        }
        Expr::Case {
            when_clauses,
            else_value,
            ..
        } => {
            for (condition, then_expr) in when_clauses {
                for_each_condition_subquery(condition, visit);
                for_each_expr_subquery(then_expr, visit);
            }
            if let Some(expr) = else_value {
                for_each_expr_subquery(expr, visit);
            }
        }
        Expr::FunctionCall { args, .. } => {
            for expr in args {
                for_each_expr_subquery(expr, visit);
            }
        }
        Expr::SpecialFunction { args, .. } => {
            for (_, expr) in args {
                for_each_expr_subquery(expr, visit);
            }
        }
        Expr::Binary { left, right, .. } => {
            for_each_expr_subquery(left, visit);
            for_each_expr_subquery(right, visit);
        }
        Expr::Literal(value) => for_each_value_subquery(value, visit),
        Expr::ArrayConstructor { elements, .. } | Expr::RowConstructor { elements, .. } => {
            for expr in elements {
                for_each_expr_subquery(expr, visit);
            }
        }
        Expr::Subscript { expr, index, .. } => {
            for_each_expr_subquery(expr, visit);
            for_each_expr_subquery(index, visit);
        }
        Expr::ArraySlice {
            expr, lower, upper, ..
        } => {
            for_each_expr_subquery(expr, visit);
            for bound in [lower, upper].into_iter().flatten() {
                for_each_expr_subquery(bound, visit);
            }
        }
        Expr::FieldAccess { expr, .. } | Expr::FunctionArg { value: expr, .. } => {
            for_each_expr_subquery(expr, visit)
        }
