//! Real-database integration tests for gateway RPC features.
//!
//! Covers:
//!   1. Overload-safe RPC signature validation (lookup, parse, match/reject/cache)
//!   2. Binary result mode (ResultFormat::Binary → bytes_to_json_typed → correct JSON)
//!   3. RPC contracts endpoint introspection query
//!   4. End-to-end RPC execution (named, positional, default, variadic)
//!   5. Inline binary decode coverage for raw SELECT expressions
//!
//! Run:
//!   DATABASE_URL="postgresql://postgres:postgres@localhost:5432/postgres" \
//!     cargo test -p qail-gateway --features manual-tests --test rpc_integration -- --nocapture
//!
//! These tests use a dedicated `qail_test` schema, isolated from application
//! tables. The schema is dropped and recreated at the start of each test
//! to avoid interference from previous runs.
#![cfg(feature = "manual-tests")]

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use qail_gateway::{GatewayConfig, GatewayState, create_router};
use qail_pg::{PgConnection, PgPool, PoolConfig, ResultFormat};
use serde_json::Value;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;
use tower::util::ServiceExt;
use url::Url;

// ═══════════════════════════════════════════════════════════════════════
// Helpers
// ═══════════════════════════════════════════════════════════════════════

/// Returns true if DATABASE_URL is set.
fn has_database_url() -> bool {
    std::env::var("DATABASE_URL").is_ok()
}

/// Connect to the database specified by DATABASE_URL.
/// Panics if the env var is set but connection fails.
async fn connect() -> PgConnection {
    connect_sql().await
}

async fn connect_sql() -> PgConnection {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let parsed = Url::parse(&database_url).expect("valid DATABASE_URL");
    let host = parsed.host_str().expect("database host");
    let port = parsed.port().unwrap_or(5432);
    let user = if parsed.username().is_empty() {
        "postgres"
    } else {
        parsed.username()
    };
    let database = parsed.path().trim_start_matches('/');
    let password = parsed.password();

    PgConnection::connect_with_password(host, port, user, database, password)
        .await
        .expect("PG SQL connection")
}

fn pool_config_from_database_url(database_url: &str) -> PoolConfig {
    let parsed = Url::parse(database_url).expect("valid DATABASE_URL");
    let host = parsed.host_str().expect("database host");
    let port = parsed.port().unwrap_or(5432);
    let user = if parsed.username().is_empty() {
        "postgres"
    } else {
        parsed.username()
    };
    let database = parsed.path().trim_start_matches('/');
    assert!(
        !database.is_empty(),
        "database name required in DATABASE_URL"
    );

    let mut config = PoolConfig::new_dev(host, port, user, database)
        .min_connections(0)
        .max_connections(4)
        .connect_timeout(Duration::from_secs(5))
        .acquire_timeout(Duration::from_secs(5));

    if let Some(password) = parsed.password() {
        config = config.password(password);
    }

    config
}

fn write_rpc_allowlist(entries: &[&str]) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "qail_rpc_allowlist_{}_{}.txt",
        std::process::id(),
        unique
    ));
    std::fs::write(&path, entries.join("\n")).expect("write rpc allowlist");
    path
}

struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
