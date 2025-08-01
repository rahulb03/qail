//! Migration receipt metadata + persistence.

use anyhow::{Result, anyhow};
use hmac::{Hmac, Mac};
use qail_core::ast::Qail;
use qail_pg::PgDriver;
use sha2::Sha256;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct MigrationReceipt {
    pub version: String,
    pub name: String,
    pub checksum: String,
    pub sql_up: String,
    pub git_sha: Option<String>,
    pub qail_version: String,
    pub actor: Option<String>,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub affected_rows_est: Option<i64>,
    pub risk_summary: Option<String>,
    pub shadow_checksum: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoredMigrationReceipt {
    pub version: String,
    pub name: Option<String>,
    pub checksum: Option<String>,
    pub sql_up: Option<String>,
    pub git_sha: Option<String>,
    pub qail_version: Option<String>,
    pub actor: Option<String>,
    pub started_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub affected_rows_est: Option<i64>,
    pub risk_summary: Option<String>,
    pub shadow_checksum: Option<String>,
    pub receipt_sig: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptSignatureStatus {
    DisabledNoKey,
    Missing,
    Valid,
    Invalid,
}

pub async fn ensure_migration_receipt_columns(driver: &mut PgDriver) -> Result<()> {
    let columns: &[(&str, &str)] = &[
        ("git_sha", "text"),
        ("qail_version", "text"),
        ("actor", "text"),
        ("started_at_ms", "bigint"),
        ("finished_at_ms", "bigint"),
        ("duration_ms", "bigint"),
        ("affected_rows_est", "bigint"),
        ("risk_summary", "text"),
        ("shadow_checksum", "text"),
        ("receipt_sig", "text"),
    ];

    for (name, ty) in columns {
        driver
            .execute_simple(&receipt_column_add_sql(name, ty))
            .await
            .map_err(|e| {
                anyhow!(
                    "Failed to ensure migration receipt column '{}': {}",
                    name,
                    e
                )
            })?;
    }
    Ok(())
}

fn receipt_column_add_sql(name: &str, ty: &str) -> String {
    format!(
        "ALTER TABLE public._qail_migrations ADD COLUMN IF NOT EXISTS \"{}\" {}",
        name.replace('"', "\"\""),
        ty
    )
}

pub async fn write_migration_receipt(
    driver: &mut PgDriver,
    receipt: &MigrationReceipt,
) -> Result<()> {
    let receipt_sig = runtime_receipt_hmac_key()
        .as_deref()
        .and_then(|key| compute_receipt_hmac(receipt, key));
    let insert_cmd = Qail::add("_qail_migrations")
        .set_value("version", receipt.version.as_str())
        .set_value("name", receipt.name.as_str())
        .set_value("checksum", receipt.checksum.as_str())
        .set_value("sql_up", receipt.sql_up.as_str())
        .set_opt("git_sha", receipt.git_sha.as_deref())
        .set_value("qail_version", receipt.qail_version.as_str())
        .set_opt("actor", receipt.actor.as_deref())
        .set_opt("started_at_ms", receipt.started_at_ms)
        .set_opt("finished_at_ms", receipt.finished_at_ms)
        .set_opt("duration_ms", receipt.duration_ms)
        .set_opt("affected_rows_est", receipt.affected_rows_est)
        .set_opt("risk_summary", receipt.risk_summary.as_deref())
        .set_opt("shadow_checksum", receipt.shadow_checksum.as_deref())
        .set_opt("receipt_sig", receipt_sig.as_deref());

    driver
        .execute(&insert_cmd)
        .await
        .map_err(|e| anyhow!("Failed to write migration receipt: {}", e))?;
    Ok(())
}

fn runtime_receipt_hmac_key() -> Option<String> {
    [
        "QAIL_MIGRATION_RECEIPT_HMAC_KEY",
        "QAIL_RECEIPT_HMAC_KEY",
        "QAIL_MIGRATION_SIGNING_KEY",
    ]
    .iter()
    .find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

pub fn verify_stored_receipt_signature(stored: &StoredMigrationReceipt) -> ReceiptSignatureStatus {
    let Some(key) = runtime_receipt_hmac_key() else {
        return ReceiptSignatureStatus::DisabledNoKey;
    };
    verify_stored_receipt_signature_with_key(stored, &key)
}

fn verify_stored_receipt_signature_with_key(
    stored: &StoredMigrationReceipt,
    key: &str,
) -> ReceiptSignatureStatus {
    let Some(sig) = stored
        .receipt_sig
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return ReceiptSignatureStatus::Missing;
    };

    let material = MigrationReceipt {
        version: stored.version.clone(),
        name: stored.name.clone().unwrap_or_default(),
        checksum: stored.checksum.clone().unwrap_or_default(),
        sql_up: stored.sql_up.clone().unwrap_or_default(),
        git_sha: stored.git_sha.clone(),
        qail_version: stored.qail_version.clone().unwrap_or_default(),
        actor: stored.actor.clone(),
        started_at_ms: stored.started_at_ms,
        finished_at_ms: stored.finished_at_ms,
        duration_ms: stored.duration_ms,
        affected_rows_est: stored.affected_rows_est,
        risk_summary: stored.risk_summary.clone(),
        shadow_checksum: stored.shadow_checksum.clone(),
    };
    let Some(expected) = compute_receipt_hmac(&material, key) else {
        return ReceiptSignatureStatus::Invalid;
    };
    let legacy_expected = compute_legacy_receipt_hmac(&material, key);
    if expected.eq_ignore_ascii_case(sig)
        || legacy_expected
            .as_deref()
            .is_some_and(|expected| expected.eq_ignore_ascii_case(sig))
    {
        ReceiptSignatureStatus::Valid
    } else {
        ReceiptSignatureStatus::Invalid
    }
}

fn compute_receipt_hmac(receipt: &MigrationReceipt, key: &str) -> Option<String> {
    compute_receipt_hmac_for_material(&canonical_receipt_material(receipt), key)
}

fn compute_legacy_receipt_hmac(receipt: &MigrationReceipt, key: &str) -> Option<String> {
    compute_receipt_hmac_for_material(&legacy_receipt_material(receipt), key)
}

fn compute_receipt_hmac_for_material(material: &str, key: &str) -> Option<String> {
    if key.trim().is_empty() {
        return None;
    }
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key.as_bytes()).ok()?;
    mac.update(material.as_bytes());
    let digest = mac.finalize().into_bytes();
    Some(digest.iter().map(|b| format!("{:02x}", b)).collect())
}

