//! Ergonomic shortcuts for common query patterns.
//!
//! These helpers make QAIL simpler than raw SQL for analytics queries.
//! All shortcuts are AST-native - no raw SQL strings!

use super::{binary, case_when, cast, col, count_filter, int, now_minus};
use crate::ast::BinaryOp;
use crate::ast::{Condition, Expr, Operator, Value};

/// Combine two expressions with OR logic: (left OR right)
///
/// # Example
/// ```ignore
/// // (h.photo_url IS NOT NULL OR EXISTS(...))
/// or_expr(is_not_null_expr("photo_url"), exists(subquery))
/// ```
pub fn or_expr(left: impl Into<Expr>, right: impl Into<Expr>) -> Expr {
    Expr::Binary {
        left: Box::new(left.into()),
        op: BinaryOp::Or,
        right: Box::new(right.into()),
        alias: None,
    }
}

/// Combine two expressions with AND logic: (left AND right)
pub fn and_expr(left: impl Into<Expr>, right: impl Into<Expr>) -> Expr {
    Expr::Binary {
        left: Box::new(left.into()),
        op: BinaryOp::And,
        right: Box::new(right.into()),
        alias: None,
    }
}

/// Numeric/string addition expression (left + right).
///
/// # Example
/// ```ignore
/// add_expr(col("total_quantity"), int(5))
/// ```
pub fn add_expr(left: impl Into<Expr>, right: impl Into<Expr>) -> Expr {
    binary(left, BinaryOp::Add, right).build()
}

/// Increment a numeric column by an integer amount.
///
/// # Example
/// ```ignore
/// // total_quantity = total_quantity + 5
/// ("total_quantity", inc("usage_daily_rollups.total_quantity", 5))
/// ```
pub fn inc(column: impl AsRef<str>, by: i64) -> Expr {
    add_expr(col(column.as_ref()), int(by))
}

/// Create a "column IS NOT NULL" expression
///
/// # Example
/// ```ignore
/// is_not_null_expr("photo_url")  // photo_url IS NOT NULL
/// ```
pub fn is_not_null_expr(column: impl AsRef<str>) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Named(column.as_ref().to_string())),
        op: BinaryOp::IsNotNull,
        right: Box::new(Expr::Literal(Value::Null)), // Placeholder, not used
        alias: None,
    }
}

/// Create a "column IS NULL" expression
pub fn is_null_expr(column: impl AsRef<str>) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Named(column.as_ref().to_string())),
        op: BinaryOp::IsNull,
        right: Box::new(Expr::Literal(Value::Null)),
        alias: None,
    }
}

/// Combine multiple conditions with AND logic
/// # Example
/// ```ignore
/// all([eq("direction", "outbound"), recent("24 hours")])
/// ```
pub fn all<I>(conditions: I) -> Vec<Condition>
where
    I: IntoIterator<Item = Condition>,
{
    conditions.into_iter().collect()
}

/// Combine two conditions with AND logic
/// # Example
/// ```ignore
/// and(eq("direction", "outbound"), recent("24 hours"))
/// ```
pub fn and(a: Condition, b: Condition) -> Vec<Condition> {
    vec![a, b]
}

/// Combine three conditions with AND logic
pub fn and3(a: Condition, b: Condition, c: Condition) -> Vec<Condition> {
    vec![a, b, c]
}

/// COUNT(*) with single WHERE condition - shorthand for count_filter
/// # Example
/// ```ignore
/// count_where(eq("direction", "outbound"))
///     .alias("messages_sent_24h")
/// ```
pub fn count_where(condition: Condition) -> super::AggregateBuilder {
    count_filter(vec![condition])
}

/// COUNT(*) with multiple WHERE conditions (AND) - shorthand for count_filter
/// # Example
/// ```ignore
/// count_where_all([eq("direction", "outbound"), recent("24 hours")])
///     .alias("messages_sent_24h")
/// ```
pub fn count_where_all<I>(conditions: I) -> super::AggregateBuilder
where
    I: IntoIterator<Item = Condition>,
{
    count_filter(conditions.into_iter().collect())
}

/// Filter for recent records (created_at > NOW() - INTERVAL)
/// AST-native: uses proper Expr nodes, not raw SQL strings!
/// # Example
/// ```ignore
/// // created_at > NOW() - INTERVAL '24 hours'
/// recent("24 hours")
/// ```
pub fn recent(duration: &str) -> Condition {
    recent_col("created_at", duration)
}

/// Filter for recent records on a custom column
/// AST-native: uses proper Expr nodes!
/// # Example
/// ```ignore
/// // updated_at > NOW() - INTERVAL '7 days'
/// recent_col("updated_at", "7 days")
/// ```
