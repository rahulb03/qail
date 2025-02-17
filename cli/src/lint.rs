//! Schema linting for best practices

use crate::colors::*;
use anyhow::Result;
use qail_core::migrate::schema::ResourceKind;
use qail_core::migrate::{ColumnType, parse_qail_file};

#[derive(Debug, Clone, PartialEq)]
pub enum LintLevel {
    Error,
    Warning,
    Info,
}

/// A lint issue found in the schema.
#[derive(Debug)]
pub struct LintIssue {
    pub level: LintLevel,
    pub table: String,
    pub column: Option<String>,
    pub message: String,
    pub suggestion: Option<String>,
}

/// Lint a schema file for best practices.
pub fn lint_schema(schema_path: &str, strict: bool) -> Result<()> {
    println!("{}", "🔍 Schema Linter".cyan().bold());
    println!();

    let schema = parse_qail_file(schema_path)
        .map_err(|e| anyhow::anyhow!("Failed to parse schema: {}", e))?;

    println!("  Linting: {}", schema_path.yellow());
    println!("  Tables: {}", schema.tables.len());
    println!();

    let mut issues: Vec<LintIssue> = Vec::new();
    issues.extend(lint_resource_issues(&schema, schema_path));

    for table in schema.tables.values() {
        let has_pk = table.columns.iter().any(|c| c.primary_key);
        if !has_pk {
            issues.push(LintIssue {
                level: LintLevel::Error,
                table: table.name.clone(),
                column: None,
                message: "Table has no primary key".to_string(),
                suggestion: Some(
                    "Add a primary key column, e.g., 'id UUID primary_key'".to_string(),
                ),
            });
        }

        for col in &table.columns {
            if col.primary_key
                && matches!(col.data_type, ColumnType::Serial | ColumnType::BigSerial)
            {
                issues.push(LintIssue {
                    level: LintLevel::Info,
                    table: table.name.clone(),
                    column: Some(col.name.clone()),
                    message: "Using SERIAL for primary key".to_string(),
                    suggestion: Some(
                        "Consider UUID for distributed systems: 'id UUID primary_key'".to_string(),
                    ),
                });
            }
        }

        let has_created_at = table.columns.iter().any(|c| c.name == "created_at");
        let has_updated_at = table.columns.iter().any(|c| c.name == "updated_at");

        if !has_created_at && table.columns.len() > 2 {
            issues.push(LintIssue {
                level: LintLevel::Warning,
                table: table.name.clone(),
                column: None,
                message: "Missing created_at column".to_string(),
                suggestion: Some(
                    "Add 'created_at TIMESTAMPTZ not_null' for audit trail".to_string(),
                ),
            });
        }

        if !has_updated_at && table.columns.len() > 2 {
            issues.push(LintIssue {
                level: LintLevel::Warning,
                table: table.name.clone(),
                column: None,
                message: "Missing updated_at column".to_string(),
                suggestion: Some(
                    "Add 'updated_at TIMESTAMPTZ not_null' for audit trail".to_string(),
                ),
            });
        }

        for col in &table.columns {
            if col.nullable && col.default.is_none() && !col.primary_key {
                // Skip certain types
                if matches!(col.data_type, ColumnType::Text | ColumnType::Jsonb) {
                    continue;
                }
                issues.push(LintIssue {
                    level: LintLevel::Info,
                    table: table.name.clone(),
                    column: Some(col.name.clone()),
                    message: "Nullable column without default".to_string(),
                    suggestion: Some(
                        "Consider adding a default value or making it NOT NULL".to_string(),
                    ),
                });
            }
        }

        for col in &table.columns {
            if col.name.ends_with("_id") && !col.primary_key && col.foreign_key.is_none() {
                issues.push(LintIssue {
                    level: LintLevel::Warning,
                    table: table.name.clone(),
                    column: Some(col.name.clone()),
                    message: "Possible FK column without references()".to_string(),
                    suggestion: Some("Consider adding '.references(\"table\", \"id\")' for referential integrity".to_string()),
                });
            }
        }

        if table.name.chars().any(|c| c.is_uppercase()) {
            issues.push(LintIssue {
                level: LintLevel::Warning,
                table: table.name.clone(),
                column: None,
                message: "Table name contains uppercase letters".to_string(),
                suggestion: Some("Use snake_case for table names".to_string()),
            });
        }
    }

    let filtered: Vec<_> = if strict {
