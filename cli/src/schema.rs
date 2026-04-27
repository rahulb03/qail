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
/// When `src_dir` is provided, also scans source for query validation + RLS audit.
pub fn check_schema(
    schema_path: &str,
    src_dir: Option<&str>,
    migrations_dir: &str,
    nplus1_deny: bool,
) -> Result<()> {
    if schema_path.contains(':') && !schema_path.starts_with("postgres") {
        let parts: Vec<&str> = schema_path.splitn(2, ':').collect();
        if parts.len() == 2 {
            println!(
                "{} {} → {}",
                "Checking migration:".cyan().bold(),
                parts[0].yellow(),
                parts[1].yellow()
            );
            return check_migration(parts[0], parts[1]);
        }
    }

    // Single schema file validation
    println!(
        "{} {}",
        "Checking schema:".cyan().bold(),
        schema_path.yellow()
    );

    let content = qail_core::schema_source::read_qail_schema_source(schema_path)
        .map_err(|e| anyhow::anyhow!("Failed to read schema source '{}': {}", schema_path, e))?;

    match parse_qail(&content) {
        Ok(schema) => {
            if let Err(validation_errors) = schema.validate() {
                return Err(anyhow::anyhow!(
                    "Schema validation failed:\n{}",
                    validation_errors.join("\n")
                ));
            }

            println!("{}", "✓ Schema is valid".green().bold());
            println!("  Tables: {}", schema.tables.len());

            // Detailed breakdown
            let mut total_columns = 0;
            let mut primary_keys = 0;
            let mut unique_constraints = 0;

            for table in schema.tables.values() {
                total_columns += table.columns.len();
                for col in &table.columns {
                    if col.primary_key {
                        primary_keys += 1;
                    }
                    if col.unique {
                        unique_constraints += 1;
                    }
                }
            }

            println!("  Columns: {}", total_columns);
            println!("  Indexes: {}", schema.indexes.len());
            println!("  Migration Hints: {}", schema.migrations.len());

            if primary_keys > 0 {
                println!("  {} {} primary key(s)", "✓".green(), primary_keys);
            }
            if unique_constraints > 0 {
                println!(
                    "  {} {} unique constraint(s)",
                    "✓".green(),
                    unique_constraints
                );
            }

            // Source scan + RLS audit (when --src is provided)
            if let Some(src) = src_dir {
                println!();
                println!("{}", "── Source Validation & RLS Audit ──".cyan().bold());
                validate_source_audit_dir(src)?;
                let mut source_schema_error_count = 0usize;

                // Use build module's Schema (has rls_enabled detection)
                let mut build_schema = qail_core::build::Schema::parse(&content)
                    .map_err(|e| anyhow::anyhow!("Failed to parse schema for audit: {}", e))?;

                // Merge migrations if directory exists
                let merged = merge_migrations_for_source_audit(&mut build_schema, migrations_dir)?;
                if merged > 0 {
                    println!(
                        "  {} Merged {} schema changes from {}",
                        "✓".green(),
                        merged,
                        migrations_dir
                    );
                }

                // Show RLS-enabled tables
                let rls_tables = build_schema.rls_tables();
                if rls_tables.is_empty() {
                    println!("  {} No RLS-enabled tables detected", "ℹ".dimmed());
                } else {
                    println!(
                        "  {} {} RLS-enabled table(s): {}",
                        "🔐".to_string().green(),
                        rls_tables.len(),
                        rls_tables.join(", ").yellow()
                    );
                }

                // Scan source files
                let usages = qail_core::build::scan_source_files(src);

                if usages.is_empty() {
                    println!("  {} No Qail queries found in {}", "ℹ".dimmed(), src);
                } else {
                    // Run validation + RLS audit
