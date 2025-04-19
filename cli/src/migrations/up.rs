//! Migration UP operations

use crate::colors::*;
use anyhow::Result;
use qail_core::migrate::{diff_schemas_checked, parse_qail_file};
use qail_core::transpiler::ToSql;
use qail_pg::driver::PgDriver;

use crate::migrations::risk::preflight_lock_risk;
use crate::migrations::verify::post_apply_verify;
use crate::migrations::{
    EnforcementMode, MigrationReceipt, acquire_migration_lock, ensure_destructive_policy_declared,
    ensure_migration_table, load_migration_policy, now_epoch_ms, runtime_actor, runtime_git_sha,
    stable_cmds_checksum, write_migration_receipt,
};
use crate::util::{parse_pg_url, redact_url};

#[derive(Clone, Copy)]
pub struct MigrateUpOptions<'a> {
    pub codebase: Option<&'a str>,
    pub force: bool,
    pub allow_destructive: bool,
    pub allow_no_shadow_receipt: bool,
    pub allow_lock_risk: bool,
    pub wait_for_lock: bool,
    pub lock_timeout_secs: Option<u64>,
}

/// Apply migrations forward using qail-pg native driver.
pub async fn migrate_up(
    schema_diff_path: &str,
    url: &str,
    options: MigrateUpOptions<'_>,
) -> Result<()> {
    let MigrateUpOptions {
        codebase,
        force,
        allow_destructive,
        allow_no_shadow_receipt,
        allow_lock_risk,
        wait_for_lock,
        lock_timeout_secs,
    } = options;

    println!(
        "{} {}",
        "Migrating UP:".cyan().bold(),
        redact_url(url).yellow()
    );

    let (old_schema, new_schema, cmds) =
        if schema_diff_path.contains(':') && !schema_diff_path.starts_with("postgres") {
            let parts: Vec<&str> = schema_diff_path.splitn(2, ':').collect();
            let old_path = parts[0];
            let new_path = parts[1];

            let old_schema = parse_qail_file(old_path)
                .map_err(|e| anyhow::anyhow!("Failed to parse old schema: {}", e))?;
            let new_schema = parse_qail_file(new_path)
                .map_err(|e| anyhow::anyhow!("Failed to parse new schema: {}", e))?;

            let cmds = diff_schemas_checked(&old_schema, &new_schema).map_err(|e| {
                anyhow::anyhow!("State-based diff unsupported for this schema pair: {}", e)
            })?;
            (old_schema, new_schema, cmds)
        } else {
            return Err(anyhow::anyhow!(
                "Please provide two .qail files: old.qail:new.qail"
            ));
        };

    if cmds.is_empty() {
        println!("{}", "No migrations to apply.".green());
        return Ok(());
    }

    println!("{} {} migration(s) to apply", "Found:".cyan(), cmds.len());
    let planned_checksum = stable_cmds_checksum(&cmds);
    let policy = load_migration_policy()?;
    println!(
        "  {} policy destructive={} lock_risk={} threshold={} shadow_receipt={} receipt_validation={}",
        "→".cyan(),
        format!("{:?}", policy.destructive).to_ascii_lowercase(),
        format!("{:?}", policy.lock_risk).to_ascii_lowercase(),
        policy.lock_risk_max_score,
        policy.require_shadow_receipt,
        format!("{:?}", policy.receipt_validation).to_ascii_lowercase()
    );

    // === PHASE 0: Codebase Impact Analysis ===
    if let Some(codebase_path) = codebase {
        use qail_core::analyzer::{CodebaseScanner, MigrationImpact};
        use std::path::Path;

        println!();
        println!("{}", "🔍 Scanning codebase for breaking changes...".cyan());

        let scanner = CodebaseScanner::new();
        let code_path = Path::new(codebase_path);

        if !code_path.exists() {
            return Err(anyhow::anyhow!(
                "Codebase path not found: {}",
                codebase_path
            ));
        }

        let code_refs = scanner.scan(code_path);
        let impact = MigrationImpact::analyze(&cmds, &code_refs, &old_schema, &new_schema);

        if !impact.safe_to_run {
            println!();
            println!(
                "{}",
                "⚠️  BREAKING CHANGES DETECTED IN CODEBASE".red().bold()
            );
            println!(
                "   {} file(s) affected, {} reference(s) found",
                impact.affected_files,
                code_refs.len()
            );
            println!();

            for change in &impact.breaking_changes {
                match change {
                    qail_core::analyzer::BreakingChange::DroppedColumn {
                        table,
                        column,
                        references,
                    } => {
                        println!(
                            "   {} {}.{} ({} refs)",
                            "DROP COLUMN".red(),
                            table.yellow(),
                            column.yellow(),
                            references.len()
                        );
                        for r in references.iter().take(3) {
                            println!(
                                "     ❌ {}:{} → uses {} in {}",
                                r.file.display(),
                                r.line,
                                column.cyan().bold(),
                                r.snippet.dimmed()
                            );
                        }
                    }
                    qail_core::analyzer::BreakingChange::DroppedTable { table, references } => {
                        println!(
                            "   {} {} ({} refs)",
                            "DROP TABLE".red(),
                            table.yellow(),
                            references.len()
                        );
                        for r in references.iter().take(3) {
                            println!(
                                "     ❌ {}:{} → {}",
                                r.file.display(),
                                r.line,
                                r.snippet.cyan()
                            );
                        }
                    }
                    _ => {}
                }
            }

            print_impact_warnings(&impact);

            if !force {
                println!();
                println!(
                    "{}",
                    "Migration BLOCKED. Fix your code first, or use --force to proceed anyway."
                        .red()
                );
                return Err(anyhow::anyhow!(
                    "Migration blocked: breaking code references detected. \
                     Update code or re-run with --force."
                ));
            } else {
                println!();
                println!(
                    "{}",
                    "⚠️  Proceeding anyway due to --force flag...".yellow()
                );
            }
        } else {
            println!(
                "   {} No verified Qail AST breaking changes detected",
                "✓".green()
            );
            print_impact_warnings(&impact);
        }
    }

    let (host, port, user, password, database) = parse_pg_url(url)?;
    let mut driver = if let Some(pwd) = password {
        PgDriver::connect_with_password(&host, port, &user, &database, &pwd)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to connect: {}", e))?
    } else {
        PgDriver::connect(&host, port, &user, &database)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to connect: {}", e))?
    };
    acquire_migration_lock(
        &mut driver,
        "migrate up",
        wait_for_lock,
        lock_timeout_secs,
        Some(database.as_str()),
    )
    .await?;

    // === PHASE 0.5: Shadow Receipt Verification ===
    if !policy.require_shadow_receipt {
        println!(
            "{}",
            "⚠️  Shadow receipt verification disabled by migrations.policy.require_shadow_receipt=false"
