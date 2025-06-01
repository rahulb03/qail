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
