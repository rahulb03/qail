//! SQL Transpiler for QAIL AST.
//!

pub(crate) mod aggregate;
/// Condition-to-SQL conversion.
pub mod conditions;
/// DDL statement transpilation (CREATE TABLE, ALTER TABLE, etc.).
pub mod ddl;
/// SQL dialect selection (PostgreSQL).
pub mod dialect;
/// DML statement transpilation (INSERT, UPDATE, DELETE).
pub mod dml;
pub(crate) mod identifier;
/// RLS policy transpilation (CREATE POLICY).
pub mod policy;
/// Core SQL generation utilities.
pub mod sql;
/// Transpiler traits (SqlGenerator, escape_identifier).
pub mod traits;

/// Vector-search transpilers.
pub mod nosql;
pub use nosql::qdrant::ToQdrant;

#[cfg(test)]
mod tests;

use crate::ast::*;
pub use conditions::ConditionToSql;
pub use dialect::Dialect;
pub use traits::SqlGenerator;
pub use traits::{escape_identifier, escape_sql_string_literal};

pub(crate) const INVALID_INSERT_SCOPE_SQL: &str = "INVALID APPLIED INSERT SCOPE";

/// Render call arguments, unwrapping [`Expr::FunctionArg`] into
/// `[VARIADIC ][name => ]value`. `Err` carries an error comment to emit in
/// place of the call.
pub(crate) fn render_function_args(
    args: &[Expr],
    generator: &dyn SqlGenerator,
    mut render: impl FnMut(&Expr) -> String,
) -> Result<String, String> {
    if let Err(error) = validate_function_args(args) {
        return Err(format!("/* ERROR: {error} */"));
    }
    Ok(args
        .iter()
        .map(|arg| match arg {
            Expr::FunctionArg {
                name,
                variadic,
                value,
            } => {
                let mut sql = String::new();
                if *variadic {
                    sql.push_str("VARIADIC ");
                }
                if let Some(name) = name {
                    sql.push_str(&generator.quote_identifier(name));
                    sql.push_str(" => ");
                }
                sql.push_str(&render(value));
                sql
            }
            other => render(other),
        })
        .collect::<Vec<_>>()
        .join(", "))
}

/// Error comment for an [`Expr::FunctionArg`] rendered outside a call.
pub(crate) const MISPLACED_FUNCTION_ARG_SQL: &str =
    "/* ERROR: named/VARIADIC argument outside a function call */";

/// Result of transpilation with extracted parameters.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TranspileResult {
    /// The SQL template with placeholders (e.g., $1, $2 or ?, ?)
    pub sql: String,
    /// The extracted parameter values in order
    pub params: Vec<Value>,
    /// Names of named parameters in order they appear (for :name → $n mapping)
    pub named_params: Vec<String>,
}

impl TranspileResult {
    /// Create a new TranspileResult.
    pub fn new(sql: impl Into<String>, params: Vec<Value>) -> Self {
        Self {
            sql: sql.into(),
            params,
            named_params: vec![],
        }
    }

    /// Create a result with no parameters.
    pub fn sql_only(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            params: Vec::new(),
            named_params: Vec::new(),
        }
    }
}

/// Trait for converting AST nodes to parameterized SQL.
pub trait ToSqlParameterized {
    /// Convert to SQL with extracted parameters (default dialect).
    fn to_sql_parameterized(&self) -> TranspileResult {
        self.to_sql_parameterized_with_dialect(Dialect::default())
    }
    /// Convert to SQL with extracted parameters for specific dialect.
    fn to_sql_parameterized_with_dialect(&self, dialect: Dialect) -> TranspileResult;
}

/// Trait for converting AST nodes to SQL.
