//! Migration DOWN (rollback) operations

use crate::colors::*;
use anyhow::Result;
use qail_core::migrate::{diff_schemas_checked, parse_qail_file};
use qail_core::prelude::{Action, Expr};
use qail_core::transpiler::ToSql;
use qail_pg::driver::PgDriver;
use std::io::{IsTerminal, Write};

use super::types::is_narrowing_type;
use crate::migrations::{
    MigrationReceipt, acquire_migration_lock, ensure_migration_table, now_epoch_ms, runtime_actor,
    runtime_git_sha, write_migration_receipt,
};
use crate::util::{parse_pg_url, redact_url};

/// Rollback migrations using qail-pg native driver.
pub async fn migrate_down(
    schema_diff_path: &str,
    url: &str,
    force: bool,
    wait_for_lock: bool,
    lock_timeout_secs: Option<u64>,
) -> Result<()> {
    println!(
        "{} {}",
        "Migrating DOWN:".cyan().bold(),
        redact_url(url).yellow()
    );

    // For rollback, user provides: current_schema:target_schema
    let cmds = if schema_diff_path.contains(':') && !schema_diff_path.starts_with("postgres") {
        let parts: Vec<&str> = schema_diff_path.splitn(2, ':').collect();
        let current_path = parts[0];
        let target_path = parts[1];

        let current_schema = parse_qail_file(current_path)
            .map_err(|e| anyhow::anyhow!("Failed to parse current schema: {}", e))?;
        let target_schema = parse_qail_file(target_path)
            .map_err(|e| anyhow::anyhow!("Failed to parse target schema: {}", e))?;

        diff_schemas_checked(&current_schema, &target_schema).map_err(|e| {
            anyhow::anyhow!("State-based diff unsupported for this schema pair: {}", e)
        })?
    } else {
        return Err(anyhow::anyhow!(
            "Rollback requires two .qail files.\n\
             Use format: qail migrate down current.qail:target.qail <url>"
        ));
    };

    if cmds.is_empty() {
        println!("{}", "No rollbacks to apply.".green());
        return Ok(());
    }

    // Check for unsafe type casts (e.g., TEXT -> INT)
    let unsafe_type_changes: Vec<_> = cmds
        .iter()
        .filter(|cmd| cmd.action == Action::AlterType)
        .filter_map(|cmd| {
            if let Some(Expr::Def {
                name, data_type, ..
            }) = cmd.columns.first()
            {
                let target = data_type.as_str();
                if is_narrowing_type(target) {
                    Some(format!("{}.{} → {}", cmd.table, name, target))
                } else {
                    None
                }
            } else {
                None
            }
        })
        .collect();

    if !unsafe_type_changes.is_empty() {
        println!();
        println!(
            "{} {}",
            "⚠️ Unsafe type changes detected!".yellow().bold(),
            "Rollback may fail.".dimmed()
        );
        println!("{}", "━".repeat(50).dimmed());
        for change in &unsafe_type_changes {
            println!("  {} {}", "•".red(), change.yellow());
        }
        println!("{}", "━".repeat(50).dimmed());
        println!(
            "{}",
            "These type narrowing operations require explicit USING clause.".dimmed()
        );
        println!(
            "{}",
            "PostgreSQL cannot automatically cast TEXT → INT.".dimmed()
        );
        println!();
        if force {
            println!(
                "{}",
                "⚠️  Proceeding anyway due to --force flag...".yellow()
            );
        } else if !std::io::stdin().is_terminal() {
            return Err(anyhow::anyhow!(
                "Rollback blocked: unsafe type changes detected in non-interactive mode.\n\
                 Re-run with --force to proceed."
            ));
        } else {
            print!("Continue anyway? [y/N] ");
            std::io::stdout().flush()?;

            let mut input = String::new();
            std::io::stdin().read_line(&mut input)?;
            if !input.trim().eq_ignore_ascii_case("y") {
                println!("{}", "Rollback cancelled.".yellow());
                return Ok(());
