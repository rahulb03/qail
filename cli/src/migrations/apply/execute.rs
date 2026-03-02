//! Main apply entry point — migrate_apply.

use super::backfill::{enforce_contract_safety, parse_backfill_spec, run_chunked_backfill};
use super::codegen::{commands_to_sql, parse_qail_to_commands_strict};
use super::discovery::{discover_migrations, phase_rank};
use super::types::{ApplyPhase, BackfillRun, MigrateDirection, MigrationFile, MigrationPhase};
use crate::backup::analyze_impact;
use crate::colors::*;
use crate::migrations::risk::preflight_lock_risk;
use crate::migrations::{
    EnforcementMode, MigrationPolicy, MigrationReceipt, ReceiptSignatureStatus,
    ReceiptValidationMode, StoredMigrationReceipt, acquire_migration_lock,
    ensure_destructive_policy_declared, ensure_migration_table, load_migration_policy,
    maybe_failpoint, now_epoch_ms, runtime_actor, runtime_git_sha, stable_cmds_checksum,
    verify_stored_receipt_signature, write_migration_receipt,
};
use crate::shadow::has_verified_shadow_receipt_with_driver;
use crate::util::parse_pg_url;
use anyhow::{Context, Result, anyhow, bail};
use qail_core::ast::Value;
use qail_core::ast::{Action, Condition, Constraint, Expr, JoinKind, Operator, TableConstraint};
use qail_core::prelude::Qail;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;

#[derive(Clone, Copy)]
pub struct MigrateApplyOptions<'a> {
    pub direction: MigrateDirection,
    pub phase_filter: ApplyPhase,
    pub codebase: Option<&'a str>,
    pub allow_contract_with_references: bool,
    pub allow_destructive: bool,
    pub allow_no_shadow_receipt: bool,
    pub allow_lock_risk: bool,
    pub adopt_existing: bool,
    pub backfill_chunk_size: usize,
    pub wait_for_lock: bool,
    pub lock_timeout_secs: Option<u64>,
}

/// Apply all pending migrations from the deltas/ folder.
///
/// Tracks applied migrations in `_qail_migrations` table so re-running
/// is safe (idempotent). Skips migrations that have already been applied.
pub async fn migrate_apply(url: &str, options: MigrateApplyOptions<'_>) -> Result<()> {
    let MigrateApplyOptions {
        direction,
        phase_filter,
        codebase,
        allow_contract_with_references,
        allow_destructive,
        allow_no_shadow_receipt,
        allow_lock_risk,
        adopt_existing,
        backfill_chunk_size,
        wait_for_lock,
        lock_timeout_secs,
    } = options;

    let migrations_dir = crate::migrations::resolve_deltas_dir(false)?;
    let policy = load_migration_policy()?;

    if matches!(direction, MigrateDirection::Down) && !matches!(phase_filter, ApplyPhase::All) {
        bail!("--phase is only supported for --direction up");
    }

    let discovered = discover_migrations(&migrations_dir, direction)?;
    if matches!(direction, MigrateDirection::Up) {
        let discovered_down = discover_migrations(&migrations_dir, MigrateDirection::Down)?;
        ensure_up_down_pairing(&discovered, &discovered_down)?;
    }
    let all_discovered = discovered.clone();
    let mut migrations: Vec<MigrationFile> = discovered
        .into_iter()
        .filter(|m| {
            if matches!(direction, MigrateDirection::Down) {
                return true;
            }
            phase_filter.allows(m.phase)
        })
        .collect();

    if migrations.is_empty() {
        let suffix = match direction {
            MigrateDirection::Up => "up.qail",
            MigrateDirection::Down => "down.qail",
        };
        println!(
            "{} No {} migrations found for phase '{}'",
            "!".yellow(),
            suffix,
            phase_filter
        );
        return Ok(());
    }

    println!(
        "{} Found {} migration file(s) (phase: {})\n",
        "→".cyan(),
        migrations.len(),
        phase_filter.to_string().yellow(),
    );

    // Connect to database
    let (host, port, user, password, database) = parse_pg_url(url)?;
    let mut pg = if let Some(password) = password {
        qail_pg::PgDriver::connect_with_password(&host, port, &user, &database, &password).await?
    } else {
        qail_pg::PgDriver::connect(&host, port, &user, &database).await?
    };

    println!("{} Connected to {}", "✓".green(), database.cyan());

    // Bootstrap migration tracking table
    ensure_migration_table(&mut pg)
        .await
        .context("Failed to create _qail_migrations table")?;
    acquire_migration_lock(
        &mut pg,
        "migrate apply",
        wait_for_lock,
        lock_timeout_secs,
        Some(database.as_str()),
    )
    .await?;
    let enforce_shadow_receipt = if matches!(direction, MigrateDirection::Up) {
        resolve_apply_shadow_receipt_policy(&policy, allow_no_shadow_receipt)?
    } else {
        false
    };

    // Query already-applied migration versions + receipt metadata.
    let status_cmd = Qail::get("_qail_migrations").columns(vec![
        "version",
        "checksum",
        "name",
        "sql_up",
        "git_sha",
        "qail_version",
        "actor",
        "started_at_ms",
        "finished_at_ms",
        "duration_ms",
        "affected_rows_est",
        "risk_summary",
        "shadow_checksum",
        "receipt_sig",
    ]);

    let (mut applied_migrations, applied_receipts): (
        HashMap<String, String>,
        HashMap<String, StoredMigrationReceipt>,
    ) = match pg.query_ast(&status_cmd).await {
        Ok(result) => {
            let mut checksums = HashMap::new();
            let mut receipts = HashMap::new();
            for row in &result.rows {
                let Some(version) = row.first().and_then(|v| v.as_ref()).cloned() else {
                    continue;
                };

                let checksum_opt = row.get(1).and_then(|v| v.as_ref()).cloned();
                checksums.insert(version.clone(), checksum_opt.clone().unwrap_or_default());
                receipts.insert(
                    version.clone(),
                    StoredMigrationReceipt {
                        version,
                        checksum: checksum_opt,
                        name: row.get(2).and_then(|v| v.as_ref()).cloned(),
                        sql_up: row.get(3).and_then(|v| v.as_ref()).cloned(),
                        git_sha: row.get(4).and_then(|v| v.as_ref()).cloned(),
                        qail_version: row.get(5).and_then(|v| v.as_ref()).cloned(),
                        actor: row.get(6).and_then(|v| v.as_ref()).cloned(),
                        started_at_ms: parse_i64_field(row.get(7).and_then(|v| v.as_ref())),
                        finished_at_ms: parse_i64_field(row.get(8).and_then(|v| v.as_ref())),
                        duration_ms: parse_i64_field(row.get(9).and_then(|v| v.as_ref())),
                        affected_rows_est: parse_i64_field(row.get(10).and_then(|v| v.as_ref())),
                        risk_summary: row.get(11).and_then(|v| v.as_ref()).cloned(),
                        shadow_checksum: row.get(12).and_then(|v| v.as_ref()).cloned(),
                        receipt_sig: row.get(13).and_then(|v| v.as_ref()).cloned(),
                    },
                );
            }
            (checksums, receipts)
        }
        Err(e) => {
            return Err(anyhow!(
                "Failed to query applied migrations from _qail_migrations: {}",
                e
            ));
        }
    };

    if matches!(direction, MigrateDirection::Up) {
        validate_receipts_against_local(
            &all_discovered,
            &applied_migrations,
            &applied_receipts,
            policy.receipt_validation,
            backfill_chunk_size,
        )?;

        if let Some(baseline_group) = active_contract_baseline_group(&applied_migrations) {
            let before = migrations.len();
            migrations.retain(|m| m.group_key.as_str() > baseline_group.as_str());
            let skipped = before.saturating_sub(migrations.len());
            if skipped > 0 {
                println!(
                    "  {} Baseline '{}' marks {} pre-baseline migration file(s) historical",
                    "✓".green(),
                    baseline_group.cyan(),
                    skipped
                );
            }
        }

        if migrations.is_empty() {
            println!(
                "{} No pending migrations found for phase '{}'",
                "✓".green(),
                phase_filter
            );
            return Ok(());
        }
    }

    // For down-direction apply, reconcile history by deleting matching applied up versions.
    // This keeps `_qail_migrations` consistent so a later `migrate apply` (up) can re-run.
    let mut applied_up_versions_by_group: HashMap<String, Vec<String>> = HashMap::new();
    if matches!(direction, MigrateDirection::Down) {
        let discovered_up = discover_migrations(&migrations_dir, MigrateDirection::Up)?;
        ensure_up_down_pairing(&discovered_up, &migrations)?;
        for up_mig in &discovered_up {
            if applied_migrations.contains_key(&up_mig.display_name) {
                applied_up_versions_by_group
                    .entry(up_mig.group_key.clone())
                    .or_default()
                    .push(up_mig.display_name.clone());
            }
        }
    }

    // Phase prerequisite check: when running --phase backfill or --phase contract,
    // verify that earlier phases for each group have already been applied.
    if matches!(direction, MigrateDirection::Up)
        && !matches!(phase_filter, ApplyPhase::All | ApplyPhase::Expand)
    {
        let all_discovered = discover_migrations(&migrations_dir, direction)?;
        // Group migrations by group_key and check prerequisites
        let mut groups: std::collections::BTreeMap<String, Vec<&MigrationFile>> =
            std::collections::BTreeMap::new();
        for m in &all_discovered {
            groups.entry(m.group_key.clone()).or_default().push(m);
        }

        for mig in &migrations {
            if let Some(group_files) = groups.get(&mig.group_key) {
                // Already applied — no need to check prerequisites
                if applied_migrations.contains_key(&mig.display_name) {
                    continue;
                }

                let required_phases: &[MigrationPhase] = match mig.phase {
                    MigrationPhase::Backfill => &[MigrationPhase::Expand],
                    MigrationPhase::Contract => &[MigrationPhase::Expand, MigrationPhase::Backfill],
                    MigrationPhase::Expand => &[],
                };

                for &req_phase in required_phases {
                    // Check if there are files for this prerequisite phase in the group
                    let prereq_files: Vec<&&MigrationFile> = group_files
                        .iter()
                        .filter(|f| f.phase == req_phase)
                        .collect();

                    for prereq in &prereq_files {
                        if !applied_migrations.contains_key(&prereq.display_name) {
                            bail!(
                                "Phase prerequisite not met for '{}': \
                                 {} phase '{}' has not been applied yet. \
                                 Run --phase {} first.",
                                mig.display_name,
                                req_phase,
                                prereq.display_name,
                                req_phase
                            );
                        }
                    }
                }
            }
        }
    }

    // Apply each pending migration
    let mut applied = 0;
    let mut skipped = 0;
    let mut current_phase = MigrationPhase::Expand;
    let mut current_group = String::new();

    for mig in &migrations {
        if mig.group_key != current_group {
            current_group = mig.group_key.clone();
            current_phase = MigrationPhase::Expand;
        }

        if matches!(direction, MigrateDirection::Up)
            && phase_rank(mig.phase) < phase_rank(current_phase)
        {
            bail!(
                "Phase ordering violation at {}: found '{}' after '{}'. Expected expand -> backfill -> contract.",
                mig.display_name,
                mig.phase,
                current_phase
            );
        }
        current_phase = mig.phase;

        print!(
            "  {} {} [{}]... ",
            "→".cyan(),
            mig.display_name,
            mig.phase.to_string().yellow()
        );

        let versions_to_delete = if matches!(direction, MigrateDirection::Down) {
            applied_up_versions_by_group
                .get(&mig.group_key)
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if matches!(direction, MigrateDirection::Down) && versions_to_delete.is_empty() {
            println!(
                "  {} {} {}",
                "‒".dimmed(),
                mig.display_name.dimmed(),
                "(group not applied; skipped)".dimmed()
            );
            skipped += 1;
            continue;
        }

        let content = fs::read_to_string(&mig.path)
            .context(format!("Failed to read {}", mig.path.display()))?;

        let mut risk_summary = format!(
            "source=folder_apply;direction={};phase={}",
            match direction {
                MigrateDirection::Up => "up",
                MigrateDirection::Down => "down",
            },
            mig.phase
        );

        let started_ms = now_epoch_ms();
        let mut chunked_backfill_spec = None;
        let (cmds, executed_sql_for_receipt, receipt_checksum, legacy_receipt_checksum) =
            if matches!(direction, MigrateDirection::Up) && mig.phase == MigrationPhase::Backfill {
                if let Some(spec) = parse_backfill_spec(&content, backfill_chunk_size)? {
                    chunked_backfill_spec = Some(spec);
                    (
                        Vec::new(),
                        content.clone(),
                        crate::time::md5_hex(&content),
                        None,
                    )
                } else {
                    let cmds = parse_qail_to_commands_strict(&content)
                        .context("Failed to compile backfill migration to AST commands")?;
                    let sql = commands_to_sql(&cmds);
                    let checksums = expected_checksums_for_commands(&cmds, &sql);
                    risk_summary.push_str(";chunked_backfill=false");
                    (cmds, sql, checksums.current, checksums.legacy)
                }
            } else {
                let cmds = parse_qail_to_commands_strict(&content)
                    .context("Failed to compile migration to AST commands")?;
                let sql = commands_to_sql(&cmds);
                let checksums = expected_checksums_for_commands(&cmds, &sql);
                (cmds, sql, checksums.current, checksums.legacy)
            };

        if matches!(direction, MigrateDirection::Up)
            && let Some(stored_checksum) = applied_migrations.get(&mig.display_name)
        {
            let receipt = ensure_applied_checksum_matches(
                &mig.display_name,
                stored_checksum,
                &receipt_checksum,
                legacy_receipt_checksum.as_deref(),
                || qail_302_migration_checksums(&content, mig.phase, backfill_chunk_size),
            )?;
            let note = match receipt {
                ReceiptMatch::Current => "(already applied)",
                ReceiptMatch::Qail302 => {
                    "(already applied by qail 3.0.2, which read a CHECK in it differently)"
                }
            };
            println!(
                "  {} {} {}",
                "‒".dimmed(),
                mig.display_name.dimmed(),
                note.dimmed()
            );
            skipped += 1;
            continue;
        }

        if matches!(direction, MigrateDirection::Up) && !cmds.is_empty() && enforce_shadow_receipt {
            let planned_checksum = stable_cmds_checksum(&cmds);
            let has_receipt =
                has_verified_shadow_receipt_with_driver(&mut pg, &planned_checksum).await?;
            if !has_receipt {
                bail!(
                    "Migration blocked: no verified shadow receipt for '{}'.\n\
                     Expected checksum: {}.\n\
                     Run 'qail migrate shadow <old.qail:new.qail> --url <db>' first, \
                     or re-run apply with --allow-no-shadow-receipt.",
                    mig.display_name,
                    planned_checksum
                );
            }
            println!(
                "  {} Verified shadow receipt checksum: {}",
                "✓".green(),
                planned_checksum.cyan()
            );
        }

        if should_run_apply_lock_risk_preflight(direction, &cmds) {
            preflight_lock_risk(
                &mut pg,
                &cmds,
                allow_lock_risk,
                policy.lock_risk,
                policy.lock_risk_max_score,
            )
            .await?;
        }

        if matches!(direction, MigrateDirection::Up) && !cmds.is_empty() {
            let mut destructive_ops = Vec::<String>::new();
            for cmd in &cmds {
                let impact = analyze_impact(&mut pg, cmd).await?;
                if impact.is_destructive {
                    destructive_ops.push(format!("{} {}", impact.operation, impact.table));
                }
            }

            enforce_apply_destructive_policy(
                &mig.display_name,
                &destructive_ops,
                &policy,
                allow_destructive,
            )?;
        }

        if matches!(direction, MigrateDirection::Down) && !cmds.is_empty() {
            enforce_apply_down_destructive_policy(
                &mig.display_name,
                &cmds,
                &policy,
                allow_destructive,
            )?;
        }

        if matches!(direction, MigrateDirection::Up) && mig.phase == MigrationPhase::Contract {
            enforce_contract_safety(
                &mig.display_name,
                &executed_sql_for_receipt,
                codebase,
                allow_contract_with_references,
            )?;
        }

        let backfill_result = if let Some(spec) = chunked_backfill_spec {
            let backfill_result = run_chunked_backfill(&mut pg, &mig.display_name, &spec)
                .await
                .with_context(|| format!("Failed to run chunked backfill {}", mig.display_name))?;
            risk_summary.push_str(&format!(
                ";chunked_backfill=true;rows_updated={};chunks={};resumed={}",
                backfill_result.rows_updated, backfill_result.chunks, backfill_result.resumed
            ));
            backfill_result
        } else {
            BackfillRun::default()
        };

        let affected_rows_est = if backfill_result.rows_updated > 0 {
            Some(backfill_result.rows_updated)
        } else {
            None
        };
        risk_summary.push_str(&format!(
            ";allow_destructive_flag={};allow_lock_risk_flag={};adopt_existing_flag={};shadow_receipt_required={};policy_destructive={:?};policy_lock_risk={:?};policy_lock_risk_max_score={}",
            allow_destructive,
            allow_lock_risk,
            adopt_existing,
            matches!(direction, MigrateDirection::Up) && enforce_shadow_receipt,
            policy.destructive,
            policy.lock_risk,
            policy.lock_risk_max_score
        ));
        if matches!(direction, MigrateDirection::Down) {
            apply_down_commands_and_reconcile_history_atomic(
                &mut pg,
                &cmds,
                ApplyDownContext {
                    migration_name: &mig.display_name,
                    started_ms,
                    executed_sql_for_receipt,
                    checksum: receipt_checksum,
                    risk_summary,
                    versions_to_delete: versions_to_delete.as_slice(),
                    failpoint_override: None,
                },
            )
            .await
            .context(format!(
                "Failed to apply down migration {}",
                mig.display_name
            ))?;

            for version in &versions_to_delete {
                applied_migrations.remove(version);
            }
            applied_up_versions_by_group.remove(&mig.group_key);
        } else {
            apply_commands_and_record_receipt_atomic(
                &mut pg,
                &cmds,
                adopt_existing,
                ApplyReceiptContext {
                    migration_name: &mig.display_name,
                    started_ms,
                    executed_sql_for_receipt,
                    checksum: receipt_checksum.clone(),
                    risk_summary,
                    affected_rows_est,
                    failpoint_override: None,
                },
            )
            .await
            .context(format!("Failed to apply migration {}", mig.display_name))?;

            applied_migrations.insert(mig.display_name.clone(), receipt_checksum);
        }

        println!("{}", "✓".green());
        applied += 1;
    }

    // Summary
    if applied > 0 {
        println!(
            "\n{}",
            format!("✓ {} migration(s) applied successfully!", applied)
                .green()
                .bold()
        );
    }
    if skipped > 0 {
        println!(
            "  {} {} migration(s) already applied (skipped)",
            "‒".dimmed(),
            skipped
        );
    }
    if applied == 0 && skipped > 0 {
        println!("\n{}", "✓ Database is up to date.".green().bold());
    }
    Ok(())
}

fn resolve_apply_shadow_receipt_policy(
    policy: &MigrationPolicy,
    allow_no_shadow_receipt: bool,
) -> Result<bool> {
    if allow_no_shadow_receipt {
        println!(
            "{}",
            "⚠️  --allow-no-shadow-receipt is ignored for native folder apply; \
             expand/backfill/contract migrations use phase guardrails instead"
                .yellow()
        );
    } else if policy.require_shadow_receipt {
        println!(
            "{}",
            "↷ Shadow receipt verification is scoped to state-diff `migrate up`; \
             native folder apply uses expand/backfill/contract guardrails"
                .yellow()
        );
    }
    Ok(false)
}

fn should_run_apply_lock_risk_preflight(direction: MigrateDirection, cmds: &[Qail]) -> bool {
    !cmds.is_empty() && matches!(direction, MigrateDirection::Up | MigrateDirection::Down)
}

fn enforce_apply_destructive_policy(
    migration_name: &str,
    destructive_ops: &[String],
    policy: &MigrationPolicy,
    allow_destructive: bool,
) -> Result<()> {
    if destructive_ops.is_empty() {
        return Ok(());
    }

    let detail = destructive_ops
        .iter()
        .take(4)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");

    ensure_destructive_policy_declared(policy, &detail)?;

    match policy.destructive {
        EnforcementMode::Deny => bail!(
            "Migration blocked: destructive operations are disabled by migrations.policy.destructive=deny (migration '{}'; examples: {}).",
            migration_name,
            detail
        ),
        EnforcementMode::RequireFlag if !allow_destructive => bail!(
            "Migration blocked: destructive operations detected in '{}'. \
             Re-run with --allow-destructive to continue (examples: {}).",
            migration_name,
            detail
        ),
        EnforcementMode::RequireFlag => {
            println!(
                "{}",
                "⚠️  Destructive changes acknowledged via --allow-destructive".yellow()
            );
        }
        EnforcementMode::Allow => {
            println!(
                "{}",
                "⚠️  Destructive changes allowed by migrations.policy.destructive=allow".yellow()
            );
        }
    }
    Ok(())
}

fn enforce_apply_down_destructive_policy(
    migration_name: &str,
    cmds: &[Qail],
    policy: &MigrationPolicy,
    allow_destructive: bool,
) -> Result<()> {
    let destructive_ops = obvious_destructive_ops(cmds);
    enforce_apply_destructive_policy(migration_name, &destructive_ops, policy, allow_destructive)
}

fn obvious_destructive_ops(cmds: &[Qail]) -> Vec<String> {
    let mut ops = Vec::new();

    for cmd in cmds {
        match cmd.action {
            Action::Drop => ops.push(format!("DROP TABLE {}", cmd.table)),
            Action::AlterDrop => {
                for col in &cmd.columns {
                    match col {
                        Expr::Named(name) => {
                            ops.push(format!("DROP COLUMN {}.{}", cmd.table, name));
                        }
                        Expr::Def { name, .. } => {
                            ops.push(format!("DROP COLUMN {}.{}", cmd.table, name));
                        }
                        _ => ops.push(format!("DROP COLUMN {}", cmd.table)),
                    }
                }
                if cmd.columns.is_empty() {
                    ops.push(format!("DROP COLUMN {}", cmd.table));
                }
            }
            Action::AlterDropConstraint => {
                let name = cmd.channel.as_deref().unwrap_or("<unknown>");
                ops.push(format!("DROP CONSTRAINT {}.{}", cmd.table, name));
            }
            Action::DropIndex => {
                let name = cmd
                    .index_def
                    .as_ref()
                    .map(|idx| idx.name.as_str())
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(cmd.table.as_str());
                ops.push(format!("DROP INDEX {}", name));
            }
            _ => {}
        }
    }

    ops
}

async fn execute_migration_commands(
    pg: &mut qail_pg::PgDriver,
    cmds: &[Qail],
    migration_name: &str,
    adopt_existing: bool,
) -> Result<()> {
    if cmds.is_empty() {
        return Ok(());
    }

    for (idx, cmd) in cmds.iter().enumerate() {
        let savepoint = if adopt_existing {
            Some(format!("qail_apply_cmd_{}", idx + 1))
        } else {
            None
        };

        if let Some(ref sp) = savepoint {
            pg.execute(&savepoint_cmd(sp)).await.map_err(|e| {
                anyhow!(
                    "Failed to create savepoint '{}' before migration command {} in '{}': {}",
                    sp,
                    idx + 1,
                    migration_name,
                    e
                )
            })?;
        }

        if let Err(err) = pg.execute(cmd).await {
            let err_text = err.to_string();
            if adopt_existing && should_adopt_existing_error(cmd.action, &err_text) {
                if let Some(ref sp) = savepoint {
                    pg.execute(&rollback_to_savepoint_cmd(sp))
                        .await
                        .map_err(|e| {
                            anyhow!(
                                "Failed to rollback to savepoint '{}' after adopting existing object in '{}': {}",
                                sp,
                                migration_name,
                                e
                            )
                        })?;
                    pg.execute(&release_savepoint_cmd(sp)).await.map_err(|e| {
                        anyhow!(
                            "Failed to release savepoint '{}' after adopting existing object in '{}': {}",
                            sp,
                            migration_name,
                            e
                        )
                    })?;
                }
                println!(
                    "  {} Adopted existing object: action={:?} target='{}' (migration='{}')",
                    "⚠".yellow(),
                    cmd.action,
                    cmd.table.cyan(),
                    migration_name
                );
                continue;
            }
            if let Some(ref sp) = savepoint {
                let _ = pg.execute(&rollback_to_savepoint_cmd(sp)).await;
            }
            return Err(anyhow!(
                "Migration command {} failed in '{}': action={:?} table='{}' error={}",
                idx + 1,
                migration_name,
                cmd.action,
                cmd.table,
                err_text
            ));
        }

        if let Some(ref sp) = savepoint {
            pg.execute(&release_savepoint_cmd(sp)).await.map_err(|e| {
                anyhow!(
                    "Failed to release savepoint '{}' after migration command {} in '{}': {}",
                    sp,
                    idx + 1,
                    migration_name,
                    e
                )
            })?;
        }
    }

    Ok(())
}

fn savepoint_cmd(name: &str) -> Qail {
    Qail {
        action: Action::Savepoint,
        savepoint_name: Some(name.to_string()),
        ..Default::default()
    }
}

fn rollback_to_savepoint_cmd(name: &str) -> Qail {
    Qail {
        action: Action::RollbackToSavepoint,
        savepoint_name: Some(name.to_string()),
        ..Default::default()
    }
}

fn release_savepoint_cmd(name: &str) -> Qail {
    Qail {
        action: Action::ReleaseSavepoint,
        savepoint_name: Some(name.to_string()),
        ..Default::default()
    }
}

fn should_adopt_existing_error(action: Action, error_text: &str) -> bool {
    if !is_adoptable_create_action(action) {
        return false;
    }

    if let Some(code) = extract_sqlstate(error_text)
        && matches!(code, "42P07" | "42710" | "42701" | "42P06" | "42723")
    {
        return true;
    }

    let lower = error_text.to_ascii_lowercase();
    lower.contains("already exists")
        || lower.contains("already has row security enabled")
        || lower.contains("already has row security forced")
}

fn is_adoptable_create_action(action: Action) -> bool {
    matches!(
        action,
        Action::Make
            | Action::Index
            | Action::CreateMaterializedView
            | Action::CreateView
            | Action::CreateFunction
            | Action::CreateTrigger
            | Action::CreateExtension
            | Action::CreateSequence
            | Action::CreateEnum
            | Action::CreatePolicy
            | Action::AlterAddConstraint
            | Action::AlterEnableRls
            | Action::AlterForceRls
    )
}

fn extract_sqlstate(error_text: &str) -> Option<&str> {
    let start = error_text.find('[')?;
    let rest = &error_text[start + 1..];
    let end = rest.find(']')?;
    let code = &rest[..end];
    if code.len() == 5 && code.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        Some(code)
    } else {
        None
    }
}

async fn verify_applied_commands_effects(
    pg: &mut qail_pg::PgDriver,
    migration_name: &str,
    cmds: &[Qail],
) -> Result<()> {
    if cmds.is_empty() {
        return Ok(());
    }

    let mut failures = Vec::<String>::new();
    let policy_expectations = collect_policy_final_expectations(cmds);
    let constraint_expectations = collect_constraint_final_expectations(cmds);

    for cmd in cmds {
        match cmd.action {
            Action::Make => {
                if !table_exists(pg, &cmd.table).await? {
                    failures.push(format!("expected table '{}' to exist", cmd.table));
                    continue;
                }
                verify_created_table_shape(pg, cmd, &mut failures).await?;
                verify_table_constraints(pg, cmd, &mut failures).await?;
            }
            Action::Alter => {
                for column in extract_column_names(&cmd.columns) {
                    if !column_exists(pg, &cmd.table, &column).await? {
                        failures.push(format!(
                            "expected column '{}.{}' to exist",
                            cmd.table, column
                        ));
                    }
                }
                verify_table_constraints(pg, cmd, &mut failures).await?;
            }
            Action::AlterAddConstraint => {
                // Verified in final-state pass below so drop/add replacements in the
                // same migration are checked by the last command's intent.
            }
            Action::Drop if table_exists(pg, &cmd.table).await? => {
                failures.push(format!("expected table '{}' to be dropped", cmd.table));
            }
            Action::Drop => {}
            Action::Index => {
                let index_name = cmd
                    .index_def
                    .as_ref()
                    .map(|idx| idx.name.as_str())
                    .unwrap_or(cmd.table.as_str());
                let index_name = strip_optional_if_exists_prefix(index_name);
                if !index_name.is_empty() && !index_exists(pg, &index_name).await? {
                    failures.push(format!("expected index '{}' to exist", index_name));
                }
            }
            Action::DropIndex => {
                let index_name = strip_optional_if_exists_prefix(&cmd.table);
                if !index_name.is_empty() && index_exists(pg, &index_name).await? {
                    failures.push(format!("expected index '{}' to be dropped", index_name));
                }
            }
            Action::AlterDrop => {
                for column in extract_column_names(&cmd.columns) {
                    if column_exists(pg, &cmd.table, &column).await? {
                        failures.push(format!(
                            "expected column '{}.{}' to be dropped",
                            cmd.table, column
                        ));
                    }
                }
            }
            Action::AlterDropConstraint => {
                // Verified in final-state pass below so drop/add replacements in the
                // same migration are checked by the last command's intent.
            }
            Action::Mod => {
                for rename_expr in cmd.columns.iter().filter_map(|col| match col {
                    Expr::Named(raw) => Some(raw.as_str()),
                    _ => None,
                }) {
                    let Some((old_col, new_col)) = parse_rename_expr(rename_expr) else {
                        continue;
                    };

                    let old_exists = column_exists(pg, &cmd.table, old_col).await?;
                    let new_exists = column_exists(pg, &cmd.table, new_col).await?;
                    if old_exists || !new_exists {
                        failures.push(format!(
                            "expected rename '{}.{} -> {}' to be applied (old_exists={}, new_exists={})",
                            cmd.table, old_col, new_col, old_exists, new_exists
                        ));
                    }
                }
            }
            Action::AlterEnableRls => match table_rls_flags(pg, &cmd.table).await? {
                Some((enabled, _)) if enabled => {}
                Some((enabled, _)) => failures.push(format!(
                    "expected table '{}' RLS enabled (relrowsecurity={})",
                    cmd.table, enabled
                )),
                None => failures.push(format!(
                    "expected table '{}' to exist for RLS enable verification",
                    cmd.table
                )),
            },
            Action::AlterForceRls => match table_rls_flags(pg, &cmd.table).await? {
                Some((_, forced)) if forced => {}
                Some((_, forced)) => failures.push(format!(
                    "expected table '{}' FORCE RLS enabled (relforcerowsecurity={})",
                    cmd.table, forced
                )),
                None => failures.push(format!(
                    "expected table '{}' to exist for FORCE RLS verification",
                    cmd.table
                )),
            },
            Action::CreatePolicy => {
                // Verified in final-state pass below so mixed drop/create sequences in the
                // same migration are checked by the last command's intent.
            }
            Action::DropPolicy => {
                // Verified in final-state pass below so mixed drop/create sequences in the
                // same migration are checked by the last command's intent.
            }
            _ => {}
        }
    }

    for ((table, constraint_name), should_exist) in constraint_expectations {
        if constraint_name.is_empty() {
            if should_exist {
                failures.push(format!(
                    "expected named constraint on table '{}' to exist",
                    table
                ));
            }
            continue;
        }
        let exists = table_constraint_exists(pg, &table, &constraint_name).await?;
        if should_exist && !exists {
            failures.push(format!(
                "expected constraint '{}.{}' to exist",
                table, constraint_name
            ));
        }
        if !should_exist && exists {
            failures.push(format!(
                "expected constraint '{}.{}' to be dropped",
                table, constraint_name
            ));
        }
    }

    for ((table, policy_name), should_exist) in policy_expectations {
        let exists = policy_exists(pg, &table, &policy_name).await?;
        if should_exist && !exists {
            failures.push(format!(
                "expected policy '{}' on table '{}' to exist",
                policy_name, table
            ));
        }
        if !should_exist && exists {
            failures.push(format!(
                "expected policy '{}' on table '{}' to be dropped",
                policy_name, table
            ));
        }
    }

    if failures.is_empty() {
        return Ok(());
    }

    let detail = failures
        .into_iter()
        .take(8)
        .collect::<Vec<_>>()
        .join("\n  - ");
    bail!(
        "Post-apply verification failed for '{}':\n  - {}",
        migration_name,
        detail
    );
}

fn split_schema_ident(name: &str) -> (&str, &str) {
    if let Some((schema, object)) = name.rsplit_once('.') {
        let schema = schema.trim();
        let object = object.trim();
        if !schema.is_empty() && !object.is_empty() {
            return (schema, object);
        }
    }
    ("public", name.trim())
}

fn strip_optional_if_exists_prefix(name: &str) -> String {
    let tokens: Vec<&str> = name.split_whitespace().collect();
    if tokens.len() >= 3
        && tokens[0].eq_ignore_ascii_case("if")
        && tokens[1].eq_ignore_ascii_case("exists")
    {
        tokens[2..].join(" ")
    } else {
        name.trim().to_string()
    }
}

fn parse_rename_expr(raw: &str) -> Option<(&str, &str)> {
    let (left, right) = raw.split_once("->")?;
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() || right.is_empty() {
        return None;
    }
    Some((left, right))
}

fn extract_column_names(columns: &[Expr]) -> Vec<String> {
    columns
        .iter()
        .filter_map(|expr| match expr {
            Expr::Named(name) => Some(name.trim().to_string()),
            Expr::Def { name, .. } => Some(name.trim().to_string()),
            _ => None,
        })
        .filter(|name| !name.is_empty())
        .collect()
}

async fn table_exists(pg: &mut qail_pg::PgDriver, table: &str) -> Result<bool> {
    let (schema, table_name) = split_schema_ident(table);
    let cmd = Qail::get("information_schema.tables")
        .column_expr(crate::util::qail_exists_projection())
        .where_eq("table_schema", schema)
        .where_eq("table_name", table_name)
        .limit(1);
    let rows = pg
        .fetch_all(&cmd)
        .await
        .with_context(|| format!("Failed table existence check for '{}'", table))?;
    Ok(!rows.is_empty())
}

fn collect_policy_final_expectations(cmds: &[Qail]) -> HashMap<(String, String), bool> {
    let mut expected = HashMap::<(String, String), bool>::new();
    for cmd in cmds {
        match cmd.action {
            Action::CreatePolicy => {
                if let Some(policy) = &cmd.policy_def {
                    expected.insert((policy.table.clone(), policy.name.clone()), true);
                }
            }
            Action::DropPolicy => {
                if let Some(policy_name) = cmd.payload.as_ref() {
                    expected.insert((cmd.table.clone(), policy_name.clone()), false);
                }
            }
            _ => {}
        }
    }
    expected
}

fn collect_constraint_final_expectations(cmds: &[Qail]) -> HashMap<(String, String), bool> {
    let mut expected = HashMap::<(String, String), bool>::new();
    for cmd in cmds {
        match cmd.action {
            Action::AlterAddConstraint => {
                let name = cmd.channel.as_deref().unwrap_or("").trim().to_string();
                expected.insert((cmd.table.clone(), name), true);
            }
            Action::AlterDropConstraint => {
                let name = cmd.channel.as_deref().unwrap_or("").trim().to_string();
                expected.insert((cmd.table.clone(), name), false);
            }
            _ => {}
        }
    }
    expected
}

async fn column_exists(pg: &mut qail_pg::PgDriver, table: &str, column: &str) -> Result<bool> {
    let (schema, table_name) = split_schema_ident(table);
    let cmd = Qail::get("information_schema.columns")
        .column_expr(crate::util::qail_exists_projection())
        .where_eq("table_schema", schema)
        .where_eq("table_name", table_name)
        .where_eq("column_name", column)
        .limit(1);
    let rows = pg.fetch_all(&cmd).await.with_context(|| {
        format!(
            "Failed column existence check for '{}.{}'",
            table_name, column
        )
    })?;
    Ok(!rows.is_empty())
}

struct LiveColumnDefinition {
    data_type: String,
    udt_name: Option<String>,
    character_maximum_length: Option<i32>,
    numeric_precision: Option<i32>,
    numeric_scale: Option<i32>,
    datetime_precision: Option<i32>,
    /// Interval field restriction, e.g. `DAY TO SECOND(3)`.
    interval_type: Option<String>,
    nullable: bool,
}

async fn live_column_definition(
    pg: &mut qail_pg::PgDriver,
    table: &str,
    column: &str,
) -> Result<Option<LiveColumnDefinition>> {
    let (schema, table_name) = split_schema_ident(table);
    let cmd = Qail::get("information_schema.columns")
        .columns([
            "data_type",
            "udt_name",
            "is_nullable",
            "character_maximum_length",
            "numeric_precision",
            "numeric_scale",
            "datetime_precision",
            "interval_type",
        ])
        .where_eq("table_schema", schema)
        .where_eq("table_name", table_name)
        .where_eq("column_name", column)
        .limit(1);
    let rows = pg.fetch_all(&cmd).await.with_context(|| {
        format!(
            "Failed column definition check for '{}.{}'",
            table_name, column
        )
    })?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let data_type = row
        .get_string(0)
        .ok_or_else(|| anyhow!("Missing data_type for '{}.{}'", table, column))?;
    let is_nullable = row
        .get_string(2)
        .ok_or_else(|| anyhow!("Missing is_nullable for '{}.{}'", table, column))?;
    Ok(Some(LiveColumnDefinition {
        data_type,
        udt_name: row.get_string(1),
        character_maximum_length: row.get_i32(3),
        numeric_precision: row.get_i32(4),
        numeric_scale: row.get_i32(5),
        datetime_precision: row.get_i32(6),
        interval_type: row.get_string(7),
        nullable: is_nullable.eq_ignore_ascii_case("YES"),
    }))
}

async fn verify_created_table_shape(
    pg: &mut qail_pg::PgDriver,
    cmd: &Qail,
    failures: &mut Vec<String>,
) -> Result<()> {
    for column in &cmd.columns {
        let Expr::Def {
            name,
            data_type,
            constraints,
        } = column
        else {
            continue;
        };

        let Some(live) = live_column_definition(pg, &cmd.table, name).await? else {
            failures.push(format!(
                "expected column '{}.{}' to exist for adopted table",
                cmd.table, name
            ));
            continue;
        };

        if !column_type_matches(data_type, &live) {
            failures.push(format!(
                "expected column '{}.{}' type '{}' but found '{}'",
                cmd.table,
                name,
                data_type,
                live_type_label(&live)
            ));
        }

        if !constraints
            .iter()
            .any(|constraint| matches!(constraint, Constraint::Nullable))
            && live.nullable
        {
            failures.push(format!(
                "expected column '{}.{}' to be NOT NULL",
                cmd.table, name
            ));
        }

        if constraints
            .iter()
            .any(|constraint| matches!(constraint, Constraint::PrimaryKey))
            && !column_has_constraint_type(pg, &cmd.table, name, "PRIMARY KEY").await?
        {
            failures.push(format!(
                "expected column '{}.{}' to be PRIMARY KEY",
                cmd.table, name
            ));
        }

        if constraints
            .iter()
            .any(|constraint| matches!(constraint, Constraint::Unique))
            && !column_has_constraint_type(pg, &cmd.table, name, "UNIQUE").await?
        {
            failures.push(format!(
                "expected column '{}.{}' to be UNIQUE",
                cmd.table, name
            ));
        }
    }

    Ok(())
}

async fn verify_table_constraints(
    pg: &mut qail_pg::PgDriver,
    cmd: &Qail,
    failures: &mut Vec<String>,
) -> Result<()> {
    for constraint in &cmd.table_constraints {
        match constraint {
            TableConstraint::PrimaryKey(columns) => {
                if !table_has_key_constraint(pg, &cmd.table, "PRIMARY KEY", columns).await? {
                    failures.push(format!(
                        "expected table '{}' to have PRIMARY KEY ({})",
                        cmd.table,
                        columns.join(", ")
                    ));
                }
            }
            TableConstraint::Unique(columns) => {
                if !table_has_key_constraint(pg, &cmd.table, "UNIQUE", columns).await? {
                    failures.push(format!(
                        "expected table '{}' to have UNIQUE ({})",
                        cmd.table,
                        columns.join(", ")
                    ));
                }
            }
            TableConstraint::TemporalKey {
                name,
                primary,
                columns,
                period,
            } => {
                let kind = if *primary { "PRIMARY KEY" } else { "UNIQUE" };
                let mut key_columns = columns.clone();
                key_columns.push(period.clone());
                if !table_has_key_constraint(pg, &cmd.table, kind, &key_columns).await?
                    || !table_has_temporal_constraint(pg, &cmd.table, name.as_deref(), kind).await?
                {
                    failures.push(format!(
                        "expected table '{}' to have {} ({}, {} WITHOUT OVERLAPS)",
                        cmd.table,
                        kind,
                        columns.join(", "),
                        period
                    ));
                }
            }
            TableConstraint::ForeignKey {
                name,
                columns,
                ref_table,
                ref_columns,
                period,
                on_delete,
                on_update,
                deferrable,
                options,
            } => {
                if *period
                    && !table_has_temporal_constraint(
                        pg,
                        &cmd.table,
                        name.as_deref(),
                        "FOREIGN KEY",
                    )
                    .await?
                {
                    failures.push(format!(
                        "expected table '{}' to have a PERIOD foreign key ({})",
                        cmd.table,
                        columns.join(", ")
                    ));
                }
                let expected = ExpectedForeignKeyConstraint {
                    name: name.as_deref(),
                    columns,
                    ref_table,
                    ref_columns,
                    on_delete: on_delete.as_deref(),
                    on_update: on_update.as_deref(),
                    deferrable: deferrable.as_deref(),
                    options,
                };
                if !table_has_foreign_key_constraint(pg, &cmd.table, &expected).await? {
                    failures.push(format!(
                        "expected table '{}' to have FOREIGN KEY ({}) REFERENCES {}({})",
