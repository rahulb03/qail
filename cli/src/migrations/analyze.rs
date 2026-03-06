//! Migration impact analyzer

use crate::colors::*;
use anyhow::Result;
use qail_core::migrate::{diff_schemas_checked, parse_qail_file};
use serde::Serialize;

use crate::sql_gen::cmd_to_sql;

#[derive(Serialize)]
struct AnalyzeJsonReport {
    schema_diff: String,
    codebase: String,
    ci_mode: bool,
    safe_to_run: bool,
    affected_files: usize,
    references_scanned: usize,
    scanned_files: Vec<AnalyzedFile>,
    breaking_changes: Vec<BreakingChangeJson>,
    warnings: Vec<WarningJson>,
}

#[derive(Serialize)]
struct AnalyzedFile {
    file: String,
    mode: String,
    references: usize,
}

#[derive(Serialize)]
struct BreakingChangeJson {
    kind: String,
    table: String,
    column: Option<String>,
    old_name: Option<String>,
    new_name: Option<String>,
    old_type: Option<String>,
    new_type: Option<String>,
    references: Vec<CodeRefJson>,
}

#[derive(Serialize)]
struct CodeRefJson {
    file: String,
    line: usize,
    query_type: String,
    snippet: String,
}

#[derive(Serialize)]
struct WarningJson {
    kind: String,
    message: String,
    references: Vec<CodeRefJson>,
}

/// Analyze migration impact. See [full docs](https://qail.rs/docs/features/analyzer).
pub fn migrate_analyze(
    schema_diff_path: &str,
    codebase_path: &str,
    ci_flag: bool,
    json_mode: bool,
) -> Result<()> {
    use qail_core::analyzer::{CodebaseScanner, MigrationImpact};
    use std::path::Path;

    // Detect CI mode: explicit flag OR environment variable
    let ci_mode = ci_flag || std::env::var("CI").is_ok() || std::env::var("GITHUB_ACTIONS").is_ok();

    if !ci_mode && !json_mode {
        println!("{}", "🔍 Migration Impact Analyzer".cyan().bold());
        println!();
    }

    let (old_schema, new_schema, cmds) =
        if schema_diff_path.contains(':') && !schema_diff_path.starts_with("postgres") {
            let parts: Vec<&str> = schema_diff_path.splitn(2, ':').collect();
            let old_path = parts[0];
            let new_path = parts[1];

            if !json_mode {
                println!("  Schema: {} → {}", old_path.yellow(), new_path.yellow());
            }

            let old = parse_qail_file(old_path)
                .map_err(|e| anyhow::anyhow!("Failed to parse old schema: {}", e))?;
            let new = parse_qail_file(new_path)
                .map_err(|e| anyhow::anyhow!("Failed to parse new schema: {}", e))?;

            let cmds = diff_schemas_checked(&old, &new).map_err(|e| {
                anyhow::anyhow!("State-based diff unsupported for this schema pair: {}", e)
            })?;
            (old, new, cmds)
        } else {
            return Err(anyhow::anyhow!(
                "Please provide two .qail files: old.qail:new.qail"
            ));
        };

    if cmds.is_empty() {
        if json_mode {
            let report = AnalyzeJsonReport {
                schema_diff: schema_diff_path.to_string(),
                codebase: codebase_path.to_string(),
                ci_mode,
                safe_to_run: true,
                affected_files: 0,
                references_scanned: 0,
                scanned_files: Vec::new(),
                breaking_changes: Vec::new(),
                warnings: Vec::new(),
            };
            println!("{}", serde_json::to_string_pretty(&report)?);
