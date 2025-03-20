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
