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
        Expr::Subquery { query, .. } | Expr::Exists { query, .. } => visit(query),
        Expr::Star
        | Expr::Named(_)
        | Expr::Aliased { .. }
        | Expr::Def { .. }
        | Expr::JsonAccess { .. }
        | Expr::Default => {}
    }
}

fn expression_subquery_complexity(expr: &Expr) -> (usize, usize, usize) {
    let mut complexity = (0, 0, 0);
    for_each_expr_subquery(expr, &mut |query| {
        let child = query_complexity(query);
        complexity.0 += 1 + child.0;
        complexity.1 += child.1;
        complexity.2 += child.2;
    });
    complexity
}

fn condition_subquery_complexity(condition: &Condition) -> (usize, usize, usize) {
    let mut complexity = expression_subquery_complexity(&condition.left);
    for_each_value_subquery(&condition.value, &mut |query| {
        let child = query_complexity(query);
        complexity.0 += 1 + child.0;
        complexity.1 += child.1;
        complexity.2 += child.2;
    });
    complexity
}

fn add_complexity(total: &mut (usize, usize, usize), child: (usize, usize, usize)) {
    total.0 += child.0;
    total.1 += child.1;
    total.2 += child.2;
}

fn validate_expr_subqueries<F>(expr: &Expr, validate: &mut F) -> Result<(), ApiError>
where
    F: FnMut(&qail_core::ast::Qail) -> Result<(), ApiError>,
{
    let mut result = Ok(());
    for_each_expr_subquery(expr, &mut |query| {
        if result.is_ok() {
            result = validate(query);
        }
    });
    result
}

fn validate_condition_subqueries<F>(condition: &Condition, validate: &mut F) -> Result<(), ApiError>
where
    F: FnMut(&qail_core::ast::Qail) -> Result<(), ApiError>,
{
    validate_expr_subqueries(&condition.left, validate)?;

    let mut result = Ok(());
    for_each_value_subquery(&condition.value, &mut |query| {
        if result.is_ok() {
            result = validate(query);
        }
    });
    result
}

fn validate_embedded_subqueries<F>(
    cmd: &qail_core::ast::Qail,
    validate: &mut F,
) -> Result<(), ApiError>
where
    F: FnMut(&qail_core::ast::Qail) -> Result<(), ApiError>,
{
    for expr in &cmd.columns {
        validate_expr_subqueries(expr, validate)?;
    }
    for expr in &cmd.distinct_on {
        validate_expr_subqueries(expr, validate)?;
    }
    if let Some(returning) = &cmd.returning {
        for expr in returning {
            validate_expr_subqueries(expr, validate)?;
        }
    }
    for cage in &cmd.cages {
        for condition in &cage.conditions {
            validate_condition_subqueries(condition, validate)?;
        }
    }
    for condition in &cmd.having {
        validate_condition_subqueries(condition, validate)?;
    }
    for join in &cmd.joins {
        if let Some(conditions) = &join.on {
            for condition in conditions {
                validate_condition_subqueries(condition, validate)?;
            }
        }
    }
    if let Some(on_conflict) = &cmd.on_conflict
        && let qail_core::ast::ConflictAction::DoUpdate { assignments } = &on_conflict.action
    {
        for (_, expr) in assignments {
            validate_expr_subqueries(expr, validate)?;
        }
    }
    for expr in from_source_args(cmd) {
        validate_expr_subqueries(expr, validate)?;
    }
    if let Some(merge) = &cmd.merge {
        if let MergeSource::Query { query, .. } = &merge.source {
            validate(query)?;
        }
        for condition in &merge.on {
            validate_condition_subqueries(condition, validate)?;
        }
        for clause in &merge.clauses {
            for condition in &clause.condition {
                validate_condition_subqueries(condition, validate)?;
            }
            match &clause.action {
                MergeAction::Update { assignments } => {
                    for (_, expr) in assignments {
                        validate_expr_subqueries(expr, validate)?;
                    }
                }
                MergeAction::Insert { values, .. } => {
                    for expr in values {
                        validate_expr_subqueries(expr, validate)?;
                    }
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
    }

    Ok(())
}

fn value_is_read_only(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().all(value_is_read_only),
        Value::Subquery(query) => qail_command_is_read_only(query),
        Value::Expr(expr) => expr_is_read_only(expr),
        _ => true,
    }
}

fn condition_is_read_only(condition: &Condition) -> bool {
    expr_is_read_only(&condition.left) && value_is_read_only(&condition.value)
}

fn expr_is_read_only(expr: &Expr) -> bool {
    match expr {
        Expr::Aggregate {
            filter,
            args,
            order_by,
            within_group,
            ..
        } => {
            args.iter().all(expr_is_read_only)
                && filter.iter().flatten().all(condition_is_read_only)
                && order_by
                    .iter()
                    .chain(within_group)
                    .flat_map(|cage| &cage.conditions)
                    .all(condition_is_read_only)
        }
        Expr::Cast { expr, .. } | Expr::Mod { col: expr, .. } | Expr::Collate { expr, .. } => {
            expr_is_read_only(expr)
        }
        Expr::Window {
            params,
            filter,
            order,
            ..
        } => {
            params.iter().all(expr_is_read_only)
                && filter.iter().flatten().all(condition_is_read_only)
                && order
                    .iter()
                    .flat_map(|cage| &cage.conditions)
                    .all(condition_is_read_only)
        }
        Expr::Case {
            when_clauses,
            else_value,
            ..
        } => {
            when_clauses.iter().all(|(condition, then_expr)| {
                condition_is_read_only(condition) && expr_is_read_only(then_expr)
            }) && else_value.as_deref().is_none_or(expr_is_read_only)
        }
        Expr::FunctionCall { args, .. } => args.iter().all(expr_is_read_only),
        Expr::SpecialFunction { args, .. } => args.iter().all(|(_, expr)| expr_is_read_only(expr)),
        Expr::Binary { left, right, .. } => expr_is_read_only(left) && expr_is_read_only(right),
        Expr::Literal(value) => value_is_read_only(value),
        Expr::ArrayConstructor { elements, .. } | Expr::RowConstructor { elements, .. } => {
            elements.iter().all(expr_is_read_only)
        }
        Expr::Subscript { expr, index, .. } => expr_is_read_only(expr) && expr_is_read_only(index),
        Expr::ArraySlice {
            expr, lower, upper, ..
        } => {
            expr_is_read_only(expr)
                && [lower, upper]
                    .into_iter()
                    .flatten()
                    .all(|bound| expr_is_read_only(bound))
        }
        Expr::FieldAccess { expr, .. } | Expr::FunctionArg { value: expr, .. } => {
            expr_is_read_only(expr)
        }
        Expr::Subquery { query, .. } | Expr::Exists { query, .. } => {
            qail_command_is_read_only(query)
        }
        Expr::Star
        | Expr::Named(_)
        | Expr::Aliased { .. }
        | Expr::Def { .. }
        | Expr::JsonAccess { .. }
        | Expr::Default => true,
    }
}

pub(crate) fn qail_command_is_read_only(cmd: &qail_core::ast::Qail) -> bool {
    let action_is_read_only = matches!(
        cmd.action,
