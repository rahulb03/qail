//! Backup utilities for safe migrations.
//!
//! Provides pre-migration impact analysis and snapshot creation.

use crate::colors::*;
use anyhow::{Result, anyhow};
use qail_core::ast::{Action, AggregateFunc, Constraint, Expr, Operator, Qail};
use qail_pg::driver::PgDriver;
use std::path::PathBuf;

use crate::migrations::types::is_safe_cast;

fn parse_count_text(raw: Option<String>, label: &str) -> Result<u64> {
    let raw = raw.ok_or_else(|| anyhow!("Missing {label} count"))?;
    raw.trim()
        .parse::<u64>()
        .map_err(|e| anyhow!("Invalid {label} count {:?}: {}", raw, e))
}

fn required_backup_row_string(row: &qail_pg::PgRow, idx: usize, label: &str) -> Result<String> {
    row.get_string(idx)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("Missing backup snapshot {}", label))
}

fn snapshot_json_string(value: &str) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|e| anyhow!("Failed to serialize backup snapshot value: {}", e))
}

fn snapshot_row_json(row: &qail_pg::PgRow) -> Result<String> {
    let mut object = serde_json::Map::new();
    for idx in 0..row.columns.len() {
        if let Some(text) = row.get_string(idx) {
            object.insert(format!("col_{}", idx), serde_json::Value::String(text));
        }
    }
    serde_json::to_string(&serde_json::Value::Object(object))
        .map_err(|e| anyhow!("Failed to serialize backup snapshot row: {}", e))
}

fn escape_tsv_field(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn backup_row_tsv(row: &qail_pg::PgRow, width: usize) -> String {
    (0..width)
        .map(|idx| {
            row.get_string(idx)
                .map(|value| escape_tsv_field(&value))
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\t")
}

fn snapshot_column_label(row: &qail_pg::PgRow, idx: usize) -> String {
    row.get_string(idx)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "*".to_string())
}

fn snapshot_filename_component(raw: &str) -> String {
    let mut safe = String::new();
    let mut last_was_separator = false;

    for ch in raw.chars() {
        let is_safe = ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.');
        if is_safe {
            safe.push(ch);
            last_was_separator = false;
        } else if !last_was_separator {
            safe.push('_');
            last_was_separator = true;
        }
    }

    let safe = safe.trim_matches(|ch| matches!(ch, '_' | '-' | '.'));
    if safe.is_empty() {
        "unnamed".to_string()
    } else {
        safe.to_string()
    }
}

/// Impact analysis result for a migration command
#[derive(Debug, Default)]
pub struct MigrationImpact {
    pub table: String,
    /// Type of operation
    pub operation: String,
    pub rows_affected: u64,
    /// Columns being dropped (if any)
    pub dropped_columns: Vec<String>,
    /// Columns whose values are at risk without being dropped.
    pub affected_columns: Vec<String>,
    pub is_destructive: bool,
}

/// Analyze the impact of a migration command
pub async fn analyze_impact(driver: &mut PgDriver, cmd: &Qail) -> Result<MigrationImpact> {
    let mut impact = MigrationImpact {
        table: cmd.table.clone(),
        operation: format!("{:?}", cmd.action),
        ..Default::default()
    };

    match cmd.action {
        Action::Drop => {
            // DROP TABLE - count all rows
            impact.operation = "DROP TABLE".to_string();
            impact.is_destructive = true;
            impact.rows_affected = count_table_rows(driver, &cmd.table).await?;
        }
        Action::AlterDrop => {
            // DROP COLUMN - count rows with non-null values
            impact.operation = "DROP COLUMN".to_string();
            impact.is_destructive = true;

            for col in &cmd.columns {
                if let Expr::Named(name) = col {
                    impact.dropped_columns.push(name.clone());
                    impact.affected_columns.push(name.clone());
                    impact.rows_affected += count_column_values(driver, &cmd.table, name).await?;
                }
            }
        }
        Action::AlterType => {
            impact.operation = "ALTER TYPE".to_string();

            if let Some((column, target_type)) = alter_type_target(cmd)
                && let Some(source_type) = column_data_type(driver, &cmd.table, &column).await?
                && is_narrowing_type_change(&source_type, &target_type)
            {
                impact.operation =
                    format!("ALTER TYPE (narrowing {} -> {})", source_type, target_type);
                impact.is_destructive = true;
                impact.affected_columns.push(column);
                impact.rows_affected = count_table_rows(driver, &cmd.table).await?;
            }
        }
        Action::AlterSetNotNull => {
            impact.operation = "ALTER SET NOT NULL".to_string();
            let table_rows = count_table_rows(driver, &cmd.table).await?;
            if table_rows > 0 {
                impact.is_destructive = true;
                impact.rows_affected = table_rows;
                impact.affected_columns = extract_named_columns(&cmd.columns);
            }
        }
        Action::Alter => {
            // ALTER TABLE (add column is usually safe)
            impact.operation = "ALTER TABLE".to_string();
            impact.is_destructive = false;
        }
        Action::Make => {
            // CREATE TABLE is safe
            impact.operation = "CREATE TABLE".to_string();
            impact.is_destructive = false;
        }
        _ => {}
    }

    Ok(impact)
}

/// Count rows in a table using AST-native query
async fn count_table_rows(driver: &mut PgDriver, table: &str) -> Result<u64> {
    // SELECT COUNT(*) FROM table (using AST)
    let cmd = count_table_rows_cmd(table);

    let rows = driver
        .fetch_all(&cmd)
        .await
        .map_err(|e| anyhow!("Failed to count rows: {}", e))?;

    if let Some(row) = rows.first() {
        return parse_count_text(row.get_string(0), "table row");
    }

    Err(anyhow!("Missing table row count result"))
}

fn count_table_rows_cmd(table: &str) -> Qail {
    Qail::get(table).column_expr(Expr::Aggregate {
        col: "*".to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: None,
        alias: None,
        args: vec![],
        order_by: vec![],
        within_group: vec![],
    })
}

/// Count non-null values in a column using AST-native query
async fn count_column_values(driver: &mut PgDriver, table: &str, column: &str) -> Result<u64> {
    // SELECT COUNT(column) FROM table WHERE column IS NOT NULL
    let cmd = count_column_values_cmd(table, column);

    let rows = driver
        .fetch_all(&cmd)
        .await
        .map_err(|e| anyhow!("Failed to count column values: {}", e))?;

    if let Some(row) = rows.first() {
        return parse_count_text(row.get_string(0), "column value");
    }

    Err(anyhow!("Missing column value count result"))
}

fn count_column_values_cmd(table: &str, column: &str) -> Qail {
    Qail::get(table).column_expr(Expr::Aggregate {
        col: column.to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: None,
