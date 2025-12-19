//! Type-safe builder methods for compile-time type checking.
//!
//! These methods use `TypedColumn<T>` and `ColumnValue<C>` to enforce
//! that values match column types at compile time.
//!
//! # Example
//! ```ignore
//! use schema::users;
//!
//! // This compiles - i64 matches INT column
//! Qail::get(users::Users).typed_eq(users::age(), 25)
//!
//! // This fails at compile time - &str doesn't match INT column  
//! Qail::get(users::Users).typed_eq(users::age(), "string")
//! ```

use crate::ast::{Cage, Condition, Expr, Operator, Qail, Value};
use crate::typed::{ColumnValue, TypedColumn};

impl Qail {
    /// Type-safe equality condition.
    ///
    /// Enforces at compile time that the value type matches the column type.
    ///
    /// # Arguments
    ///
    /// * `col` — Typed column descriptor.
    /// * `value` — Value whose type must match the column's type marker.
    pub fn typed_eq<T, V>(mut self, col: TypedColumn<T>, value: V) -> Self
    where
        V: Into<Value> + ColumnValue<T>,
    {
        let condition = Condition {
            left: Expr::Named(col.name().to_string()),
            op: Operator::Eq,
            value: value.into(),
            is_array_unnest: false,
        };
        self.add_condition(condition);
        self
    }

    /// Type-safe not-equal condition.
    ///
    /// # Arguments
    ///
    /// * `col` — Typed column descriptor.
    /// * `value` — Value whose type must match the column's type marker.
    pub fn typed_ne<T, V>(mut self, col: TypedColumn<T>, value: V) -> Self
    where
        V: Into<Value> + ColumnValue<T>,
    {
        let condition = Condition {
            left: Expr::Named(col.name().to_string()),
            op: Operator::Ne,
            value: value.into(),
            is_array_unnest: false,
        };
        self.add_condition(condition);
        self
    }

    /// Type-safe greater-than condition.
    ///
    /// # Arguments
    ///
    /// * `col` — Typed column descriptor.
    /// * `value` — Value whose type must match the column's type marker.
    pub fn typed_gt<T, V>(mut self, col: TypedColumn<T>, value: V) -> Self
    where
        V: Into<Value> + ColumnValue<T>,
    {
        let condition = Condition {
            left: Expr::Named(col.name().to_string()),
            op: Operator::Gt,
            value: value.into(),
            is_array_unnest: false,
        };
        self.add_condition(condition);
        self
    }

    /// Type-safe less-than condition.
    ///
    /// # Arguments
    ///
    /// * `col` — Typed column descriptor.
    /// * `value` — Value whose type must match the column's type marker.
    pub fn typed_lt<T, V>(mut self, col: TypedColumn<T>, value: V) -> Self
    where
        V: Into<Value> + ColumnValue<T>,
    {
        let condition = Condition {
            left: Expr::Named(col.name().to_string()),
            op: Operator::Lt,
            value: value.into(),
            is_array_unnest: false,
        };
        self.add_condition(condition);
        self
    }

    /// Type-safe greater-than-or-equal condition.
