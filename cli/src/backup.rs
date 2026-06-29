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

