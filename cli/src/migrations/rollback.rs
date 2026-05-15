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
