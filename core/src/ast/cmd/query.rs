//! Query builder methods for Qail.
//!
//! Common fluent methods: columns, filter, join, order_by, limit, etc.

use crate::ast::{
    Cage, CageKind, Condition, Expr, Join, JoinKind, LogicalOp, Operator, Qail, SortOrder, Value,
};

impl Qail {
    /// Set LIMIT.
    pub fn limit(mut self, n: i64) -> Self {
        self.cages.push(Cage {
            kind: CageKind::Limit(usize::try_from(n).unwrap_or(0)),
            conditions: vec![],
            logical_op: LogicalOp::And,
        });
        self
    }

    /// SELECT * (all columns).
    pub fn select_all(mut self) -> Self {
        self.columns.push(Expr::Star);
        self
    }

    /// Add columns by name.
    pub fn columns<I, S>(mut self, cols: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.columns.extend(
            cols.into_iter()
                .map(|c| Expr::Named(c.as_ref().to_string())),
        );
        self
    }

    /// Add a single column by name.
    pub fn column(mut self, col: impl AsRef<str>) -> Self {
        self.columns.push(Expr::Named(col.as_ref().to_string()));
        self
    }

    /// Add a computed expression as a SELECT column.
    ///
    /// Use this for subqueries, aggregates, CASE WHEN, COALESCE, etc.
    ///
    /// # Example
    /// ```ignore
    /// use qail_core::ast::builders::{subquery, coalesce, col, text};
    /// use qail_core::ast::builders::ExprExt;
    ///
    /// Qail::get("orders")
    ///     .columns(&["id", "status"])
    ///     .select_expr(
    ///         subquery(Qail::get("order_items")
    ///             .column("sum(amount)")
    ///             .eq("order_id", col("orders.id")))
    ///         .with_alias("total_amount")
    ///     )
    ///     .select_expr(
    ///         coalesce([col("nickname"), col("first_name"), text("Guest")])
    ///             .alias("display_name")
    ///     )
    /// ```
    pub fn select_expr(mut self, expr: impl Into<Expr>) -> Self {
        self.columns.push(expr.into());
        self
    }

    /// Add multiple computed expressions as SELECT columns.
    ///
    /// # Example
    /// ```ignore
    /// .select_exprs([
    ///     count().alias("total"),
    ///     sum("amount").alias("grand_total"),
    /// ])
    /// ```
    pub fn select_exprs<I, E>(mut self, exprs: I) -> Self
    where
        I: IntoIterator<Item = E>,
        E: Into<Expr>,
    {
        self.columns.extend(exprs.into_iter().map(|e| e.into()));
        self
    }

    /// Add a WHERE filter with an operator and value.
    pub fn filter(
        mut self,
        column: impl AsRef<str>,
        op: Operator,
        value: impl Into<Value>,
    ) -> Self {
        let filter_cage = self
            .cages
            .iter_mut()
            .find(|c| matches!(c.kind, CageKind::Filter) && c.logical_op == LogicalOp::And);

        let condition = Condition {
            left: Expr::Named(column.as_ref().to_string()),
            op,
            value: value.into(),
            is_array_unnest: false,
        };

        if let Some(cage) = filter_cage {
            cage.conditions.push(condition);
        } else {
            self.cages.push(Cage {
                kind: CageKind::Filter,
                conditions: vec![condition],
                logical_op: LogicalOp::And,
            });
        }
        self
    }

    /// Add an OR filter condition.
    pub fn or_filter(
        mut self,
        column: impl AsRef<str>,
        op: Operator,
        value: impl Into<Value>,
    ) -> Self {
        let condition = Condition {
            left: Expr::Named(column.as_ref().to_string()),
            op,
            value: value.into(),
            is_array_unnest: false,
        };

        let or_filter_cage = self
            .cages
            .iter_mut()
            .find(|c| matches!(c.kind, CageKind::Filter) && c.logical_op == LogicalOp::Or);

        if let Some(cage) = or_filter_cage {
            cage.conditions.push(condition);
        } else {
            self.cages.push(Cage {
                kind: CageKind::Filter,
                conditions: vec![condition],
                logical_op: LogicalOp::Or,
            });
        }
        self
    }

    /// Filter: column = value.
    pub fn where_eq(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Eq, value)
    }

    /// Filter: column = value (alias for `where_eq`).
    pub fn eq(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Eq, value)
    }

    /// Filter: column != value.
    pub fn ne(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Ne, value)
    }

    /// Filter: column > value.
    pub fn gt(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Gt, value)
    }
    /// Filter: column >= value.
    pub fn gte(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Gte, value)
    }

    /// Filter: column < value
    pub fn lt(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Lt, value)
    }

    /// Filter: column <= value.
    pub fn lte(self, column: impl AsRef<str>, value: impl Into<Value>) -> Self {
        self.filter(column, Operator::Lte, value)
    }

    /// Filter: column IS NULL.
    pub fn is_null(self, column: impl AsRef<str>) -> Self {
        self.filter(column, Operator::IsNull, Value::Null)
    }

    /// Filter: column IS NOT NULL.
    pub fn is_not_null(self, column: impl AsRef<str>) -> Self {
        self.filter(column, Operator::IsNotNull, Value::Null)
    }

    /// Filter: column LIKE pattern.
    pub fn like(self, column: impl AsRef<str>, pattern: impl Into<Value>) -> Self {
        self.filter(column, Operator::Like, pattern)
    }

    /// Filter: column ILIKE pattern.
    pub fn ilike(self, column: impl AsRef<str>, pattern: impl Into<Value>) -> Self {
        self.filter(column, Operator::ILike, pattern)
    }

    /// Filter: does `text` contain any element from `array_column`?
    ///
    /// Generates an `EXISTS (SELECT 1 FROM unnest(array_column) _el WHERE ...)`
    /// predicate with case-insensitive matching.
    pub fn array_elem_contained_in_text(
        self,
        array_column: impl AsRef<str>,
        text: impl Into<Value>,
    ) -> Self {
        self.filter_cond(Condition {
            left: Expr::Named(array_column.as_ref().to_string()),
            op: Operator::ArrayElemContainedInText,
            value: text.into(),
            is_array_unnest: true,
        })
    }

