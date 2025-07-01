//! Battle Test: Mid-query PostgreSQL restart and recovery.
//!
//! Purpose:
//! - Force a server restart while a long query is running.
//! - Verify in-flight query fails fast with a transient/restart-class error.
//! - Verify fresh reconnect succeeds after server comes back.
//!
//! Run:
//!   QAIL_RESTART_CMD='brew services restart postgresql@18' \
//!   cargo run --release -p qail-pg --example battle_restart
//!
//! Optional env:
//! - DATABASE_URL
//! - QAIL_PG_HOST / PGHOST (default: localhost)
//! - QAIL_PG_PORT / PGPORT (default: 5432)
//! - QAIL_PG_USER / PGUSER (default: postgres)
//! - QAIL_PG_DB / PGDATABASE (default: postgres)
//! - QAIL_PG_PASSWORD / PGPASSWORD (optional)
//! - QAIL_RESTART_DELAY_MS (default: 1200)
//! - QAIL_LONG_QUERY_SECONDS (default: 20)
//! - QAIL_RECOVERY_TIMEOUT_MS (default: 30000)
//! - QAIL_RETRY_INTERVAL_MS (default: 250)

use qail_core::ast::Qail;
use qail_pg::{PgDriver, PgError};
use std::process::Command;
use std::time::{Duration, Instant};

const DEFAULT_RESTART_DELAY_MS: u64 = 1200;
const DEFAULT_LONG_QUERY_SECONDS: u64 = 20;
const DEFAULT_RECOVERY_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_RETRY_INTERVAL_MS: u64 = 250;

#[derive(Clone, Debug)]
enum ConnectionTarget {
    DatabaseUrl(String),
    Params {
        host: String,
        port: u16,
        user: String,
        database: String,
        password: Option<String>,
    },
}

impl ConnectionTarget {
    async fn connect(&self) -> Result<PgDriver, PgError> {
        match self {
            Self::DatabaseUrl(url) => PgDriver::connect_url(url).await,
            Self::Params {
                host,
                port,
                user,
                database,
                password,
            } => {
                if let Some(password) = password {
                    PgDriver::connect_with_password(host, *port, user, database, password).await
                } else {
                    PgDriver::connect(host, *port, user, database).await
                }
            }
        }
    }
}

fn env_first(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn env_u64(key: &str, default: u64) -> Result<u64, String> {
    match std::env::var(key) {
        Ok(raw) => raw
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("{key} must be an integer, got '{raw}'")),
        Err(_) => Ok(default),
    }
}

fn load_target() -> Result<ConnectionTarget, String> {
    if let Some(url) = env_first(&["DATABASE_URL"]) {
        return Ok(ConnectionTarget::DatabaseUrl(url));
    }

    let host = env_first(&["QAIL_PG_HOST", "PGHOST"]).unwrap_or_else(|| "localhost".to_string());
    let port_raw = env_first(&["QAIL_PG_PORT", "PGPORT"]).unwrap_or_else(|| "5432".to_string());
    let port = port_raw
        .parse::<u16>()
        .map_err(|_| format!("Invalid port: {port_raw}"))?;
    let user = env_first(&["QAIL_PG_USER", "PGUSER"]).unwrap_or_else(|| "postgres".to_string());
    let database =
        env_first(&["QAIL_PG_DB", "PGDATABASE"]).unwrap_or_else(|| "postgres".to_string());
    let password = env_first(&["QAIL_PG_PASSWORD", "PGPASSWORD"]);

    Ok(ConnectionTarget::Params {
        host,
        port,
        user,
        database,
        password,
    })
}

fn run_shell(command: &str) -> Result<(), String> {
    let output = Command::new("sh")
        .arg("-c")
        .arg(command)
        .output()
        .map_err(|e| format!("Failed to spawn restart command: {e}"))?;

    if output.status.success() {
        return Ok(());
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(format!(
        "Restart command failed (status: {:?})\nstdout: {}\nstderr: {}",
        output.status.code(),
