//! Version-driven rollback operations from migration history.

use crate::colors::*;
use crate::migrations::apply::{
    MigrateDirection, MigrationFile, commands_to_sql, compute_expected_migration_checksums,
    discover_migrations, parse_qail_to_commands_strict, qail_302_migration_checksums,
};
use crate::migrations::{
    MigrationReceipt, ReceiptSignatureStatus, ReceiptValidationMode, StoredMigrationReceipt,
    acquire_migration_lock, ensure_migration_table, load_migration_policy, maybe_failpoint,
    now_epoch_ms, runtime_actor, runtime_git_sha, verify_stored_receipt_signature,
    write_migration_receipt,
};
use crate::util::parse_pg_url;
use anyhow::{Context, Result, anyhow, bail};
use qail_core::prelude::{Qail, SortOrder};
use qail_pg::driver::PgDriver;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;

/// Roll back applied folder migrations to a target version.
///
/// `to_version` semantics:
/// - exact applied up version: roll back everything applied *after* this version
/// - `base` / `0` / `root`: roll back all applied folder migrations
pub async fn migrate_rollback(
    to_version: &str,
    url: &str,
    wait_for_lock: bool,
    lock_timeout_secs: Option<u64>,
) -> Result<()> {
    println!(
        "{} {}",
        "Rolling back to:".cyan().bold(),
        to_version.yellow()
    );
    let policy = load_migration_policy()?;

    let migrations_dir = crate::migrations::resolve_deltas_dir(false)?;
    let up = discover_migrations(&migrations_dir, MigrateDirection::Up)?;
    let down = discover_migrations(&migrations_dir, MigrateDirection::Down)?;
    ensure_up_has_down_pairing(&up, &down)?;

    let down_by_group = index_down_by_group(&down)?;
    let mut up_by_version = HashMap::<String, MigrationFile>::new();
    for mig in up {
        up_by_version.insert(mig.display_name.clone(), mig);
    }

    let (host, port, user, password, database) = parse_pg_url(url)?;
    let mut driver = if let Some(pwd) = password {
        PgDriver::connect_with_password(&host, port, &user, &database, &pwd)
            .await
            .map_err(|e| anyhow!("Failed to connect: {}", e))?
    } else {
        PgDriver::connect(&host, port, &user, &database)
            .await
            .map_err(|e| anyhow!("Failed to connect: {}", e))?
    };

    ensure_migration_table(&mut driver)
        .await
        .map_err(|e| anyhow!("Failed to bootstrap migration table: {}", e))?;
    acquire_migration_lock(
        &mut driver,
        "migrate rollback",
        wait_for_lock,
        lock_timeout_secs,
        Some(database.as_str()),
    )
    .await?;

    let history_cmd = Qail::get("_qail_migrations")
        .columns(vec![
            "version",
            "id",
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
        ])
        .order_by("id", SortOrder::Asc);
    let history = driver
        .query_ast(&history_cmd)
        .await
        .map_err(|e| anyhow!("Failed to query migration history: {}", e))?;

    let mut applied_versions = Vec::<String>::new();
    let mut applied_receipts = HashMap::<String, StoredMigrationReceipt>::new();
    for row in &history.rows {
        let Some(version) = row.first().and_then(|v| v.as_ref()).cloned() else {
            continue;
        };
        if up_by_version.contains_key(&version) {
            applied_versions.push(version.clone());
            applied_receipts.insert(
                version.clone(),
                StoredMigrationReceipt {
                    version,
                    checksum: row.get(2).and_then(|v| v.as_ref()).cloned(),
                    name: row.get(3).and_then(|v| v.as_ref()).cloned(),
                    sql_up: row.get(4).and_then(|v| v.as_ref()).cloned(),
                    git_sha: row.get(5).and_then(|v| v.as_ref()).cloned(),
                    qail_version: row.get(6).and_then(|v| v.as_ref()).cloned(),
                    actor: row.get(7).and_then(|v| v.as_ref()).cloned(),
                    started_at_ms: parse_i64_field(row.get(8).and_then(|v| v.as_ref())),
                    finished_at_ms: parse_i64_field(row.get(9).and_then(|v| v.as_ref())),
                    duration_ms: parse_i64_field(row.get(10).and_then(|v| v.as_ref())),
                    affected_rows_est: parse_i64_field(row.get(11).and_then(|v| v.as_ref())),
                    risk_summary: row.get(12).and_then(|v| v.as_ref()).cloned(),
                    shadow_checksum: row.get(13).and_then(|v| v.as_ref()).cloned(),
                    receipt_sig: row.get(14).and_then(|v| v.as_ref()).cloned(),
                },
            );
        }
    }

    if applied_versions.is_empty() {
        println!(
            "{}",
            "No applied folder migrations found to roll back.".green()
        );
        return Ok(());
    }

    let target = normalize_target_version(to_version);
    let mut up_group_by_version = HashMap::<String, String>::new();
    for version in &applied_versions {
        let group = up_by_version
            .get(version)
            .map(|m| m.group_key.clone())
            .ok_or_else(|| {
                anyhow!(
                    "Missing migration metadata for applied version '{}'",
                    version
                )
            })?;
        up_group_by_version.insert(version.clone(), group);
    }

    let plan = plan_rollbacks(&applied_versions, &up_group_by_version, target)?;
    if plan.versions_to_delete.is_empty() {
        let label = target.unwrap_or("base");
        println!(
            "{} Already at requested target {}",
            "✓".green(),
            label.cyan()
        );
        return Ok(());
    }

    println!(
        "{} {} group rollback(s), {} applied version(s) to remove",
        "→".cyan(),
        plan.groups_to_rollback.len(),
        plan.versions_to_delete.len()
    );

    validate_rollback_receipts(
        &plan.versions_to_delete,
        &up_by_version,
        &applied_receipts,
        policy.receipt_validation,
    )?;

    let target_label = target.unwrap_or("base");
    let rollback_version =
        execute_rollback_plan_atomic(&mut driver, &plan, &down_by_group, target_label, None)
            .await?;

    println!(
        "{}",
        format!(
            "✓ Rolled back {} group(s) / {} version(s) to {}",
            plan.groups_to_rollback.len(),
            plan.versions_to_delete.len(),
            target_label
        )
        .green()
        .bold()
    );
    println!("  Recorded rollback receipt: {}", rollback_version.cyan());
    Ok(())
}

async fn execute_rollback_plan_atomic(
    driver: &mut PgDriver,
    plan: &RollbackPlan,
    down_by_group: &HashMap<String, MigrationFile>,
    target_label: &str,
    failpoint_override: Option<&str>,
) -> Result<String> {
    driver
        .begin()
        .await
        .map_err(|e| anyhow!("Failed to begin rollback transaction: {}", e))?;
    let started_ms = now_epoch_ms();

    let mut executed_sql = String::new();
    for (idx, group) in plan.groups_to_rollback.iter().enumerate() {
        let Some(down_migration) = down_by_group.get(group) else {
            let _ = driver.rollback().await;
            return Err(anyhow!(
                "Missing down migration for group '{}'. Reconcile migration files before rollback.",
                group
            ));
        };

        let content = match fs::read_to_string(&down_migration.path) {
            Ok(content) => content,
            Err(err) => {
