//! Schema validation and diff operations

use crate::colors::*;
use crate::migrations::types::{MigrationClass, classify_migration};
use anyhow::Result;
use qail_core::migrate::{Schema, diff_schemas_checked, parse_qail, parse_qail_file};
use qail_core::prelude::*;
use qail_core::transpiler::Dialect;
use std::collections::BTreeSet;
use std::path::Path;

/// Output format for schema operations.
#[derive(Clone)]
pub enum OutputFormat {
    Sql,
    Json,
    Pretty,
}

fn cmds_wire_json(cmds: &[Qail], dialect: Dialect) -> serde_json::Value {
    let rows = cmds
        .iter()
        .map(|cmd| {
            serde_json::json!({
                "wire": qail_core::wire::encode_cmd_text(cmd),
                "sql": cmd.to_sql_with_dialect(dialect),
                "action": format!("{}", cmd.action),
                "table": cmd.table.clone(),
            })
        })
        .collect();
    serde_json::Value::Array(rows)
}

pub(crate) fn schema_for_live_table_index_diff(
    mut schema: Schema,
    skipped: &mut BTreeSet<&'static str>,
) -> Schema {
    macro_rules! clear_family {
        ($field:ident, $label:literal) => {
            if !schema.$field.is_empty() {
                skipped.insert($label);
                schema.$field.clear();
            }
        };
    }

    clear_family!(comments, "comments");
    clear_family!(enums, "enums");
    clear_family!(extensions, "extensions");
    clear_family!(functions, "functions");
    clear_family!(grants, "grants");
    clear_family!(policies, "policies");
    clear_family!(resources, "resources");
    clear_family!(sequences, "sequences");
    clear_family!(triggers, "triggers");
    clear_family!(views, "views");

    schema
}

fn merge_migrations_for_source_audit(
    build_schema: &mut qail_core::build::Schema,
    migrations_dir: &str,
) -> Result<usize> {
    if !Path::new(migrations_dir).exists() {
        return Ok(0);
    }

    build_schema
        .merge_migrations(migrations_dir)
        .map_err(|e| anyhow::anyhow!("Failed to merge migrations from {}: {}", migrations_dir, e))
}

fn validate_source_audit_dir(src: &str) -> Result<()> {
    let path = Path::new(src);
    if !path.exists() {
        return Err(anyhow::anyhow!("Source directory '{}' not found", src));
    }
    if !path.is_dir() {
        return Err(anyhow::anyhow!("Source path '{}' is not a directory", src));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RlsCoverageStats {
    scoped: usize,
    total_on_rls_tables: usize,
    percent: u32,
}

fn rls_coverage_stats(
    build_schema: &qail_core::build::Schema,
    usages: &[qail_core::build::QailUsage],
) -> Option<RlsCoverageStats> {
    let mut scoped = 0usize;
    let mut total_on_rls_tables = 0usize;

    for usage in usages {
        if build_schema.is_rls_table(&usage.table) {
            total_on_rls_tables += 1;
            if usage.has_rls {
                scoped += 1;
            }
        }
    }

    (total_on_rls_tables > 0).then(|| RlsCoverageStats {
        scoped,
        total_on_rls_tables,
        percent: (scoped as f64 / total_on_rls_tables as f64 * 100.0) as u32,
    })
}

/// Validate a QAIL schema file with detailed error reporting.
