//! ALTER TABLE Operations (AST-native)
//!
//! All ALTER TABLE operations as typed enums - no raw SQL!
//!
//! # Example
//! ```ignore
//! use qail_core::migrate::alter::{AlterTable, AlterOp};
//!
//! let alter = AlterTable::new("users")
//!     .add_column(Column::new("bio", ColumnType::Text))
//!     .drop_column("legacy_field")
//!     .rename_column("username", "handle");
//! ```

use super::schema::{CheckExpr, Column};
use super::types::ColumnType;

/// ALTER TABLE operation
#[derive(Debug, Clone)]
pub enum AlterOp {
    /// ADD COLUMN.
    AddColumn(Box<Column>),
    /// DROP COLUMN \[CASCADE\].
    DropColumn {
        /// Column name.
        name: String,
        /// Whether to CASCADE.
        cascade: bool,
    },
    /// RENAME COLUMN old TO new.
    RenameColumn {
        /// Original column name.
        from: String,
        /// New column name.
        to: String,
    },
    /// ALTER COLUMN TYPE [USING expr].
    AlterType {
        /// Column name.
        column: String,
        /// New data type.
        new_type: ColumnType,
        /// Optional USING expression for type conversion.
        using: Option<String>,
    },
    /// ALTER COLUMN SET NOT NULL.
    SetNotNull(String),
    /// ALTER COLUMN DROP NOT NULL.
    DropNotNull(String),
    /// ALTER COLUMN SET DEFAULT expr.
    SetDefault {
        /// Column name.
        column: String,
        /// Default expression.
        expr: String,
    },
    /// ALTER COLUMN DROP DEFAULT.
    DropDefault(String),
    /// ADD CONSTRAINT.
    AddConstraint {
        /// Constraint name.
        name: String,
        /// Constraint definition.
        constraint: TableConstraint,
    },
    /// DROP CONSTRAINT \[CASCADE\].
    DropConstraint {
        /// Constraint name.
        name: String,
        /// Whether to CASCADE.
        cascade: bool,
    },
    /// RENAME TO new_name.
    RenameTable(String),
    /// SET SCHEMA new_schema.
    SetSchema(String),
    /// ENABLE / DISABLE ROW LEVEL SECURITY.
    SetRowLevelSecurity(bool),
    /// FORCE / NO FORCE ROW LEVEL SECURITY.
    ForceRowLevelSecurity(bool),
}

/// Table-level constraints
#[derive(Debug, Clone)]
pub enum TableConstraint {
    /// PRIMARY KEY (columns).
    PrimaryKey(Vec<String>),
    /// UNIQUE (columns).
    Unique(Vec<String>),
    /// CHECK (expr).
    Check(CheckExpr),
    /// FOREIGN KEY (cols) REFERENCES table(ref_cols)
    ForeignKey {
        /// Source columns.
        columns: Vec<String>,
        /// Referenced table.
        ref_table: String,
        /// Referenced columns.
        ref_columns: Vec<String>,
    },
    /// EXCLUDE USING method (...)
    Exclude {
        /// Index method.
        method: String,
        /// Exclusion elements.
        elements: Vec<String>,
    },
}

/// Fluent builder for ALTER TABLE statements
