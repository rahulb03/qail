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
        let previous = std::env::var(key).ok();
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => unsafe {
                std::env::set_var(self.key, value);
            },
            None => unsafe {
                std::env::remove_var(self.key);
            },
        }
    }
}

fn init_test_tracing() {
    static TRACING_INIT: Once = Once::new();
    TRACING_INIT.call_once(|| {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("off"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_test_writer()
            .try_init();
    });
}

async fn build_rpc_router(allowlist: &[&str]) -> axum::Router {
    init_test_tracing();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let pool = PgPool::connect(pool_config_from_database_url(&database_url))
        .await
        .expect("pool");
    let allowlist_path = write_rpc_allowlist(allowlist);
    let config = GatewayConfig {
        production_strict: false,
        require_auth: false,
        bind_address: "127.0.0.1:0".to_string(),
        database_url,
        rpc_allowlist_path: Some(allowlist_path.to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    };
    let state = GatewayState::new_embedded(pool, config)
        .await
        .expect("embedded gateway state");
    create_router(Arc::new(state), &[])
}

async fn response_json(response: axum::response::Response) -> Value {
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read response body");
    serde_json::from_slice(&body).expect("valid json response")
}

async fn integration_test_serial_guard() -> tokio::sync::OwnedSemaphorePermit {
    static SEM: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    Arc::clone(SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1))))
        .acquire_owned()
        .await
        .expect("serial permit")
}

/// One-time schema setup guard — prevents parallel test DDL races.
static SCHEMA_INIT: Once = Once::new();
static SCHEMA_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ensure the `qail_test` schema and test functions exist.
/// Uses `Once` so only the first test to arrive does the DDL;
/// other tests wait until it's done.
async fn ensure_schema() {
    if !has_database_url() {
        return;
    }

    // Fast path: already initialized.
    if SCHEMA_READY.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }

    // Slow path: first caller runs DDL; others spin-wait.
    let mut did_init = false;
    SCHEMA_INIT.call_once(|| {
        did_init = true;
    });

    if did_init {
        let mut pg = connect_sql().await;
        // Drop and recreate to guarantee a clean slate.
        pg.execute_simple("DROP SCHEMA IF EXISTS qail_test CASCADE")
            .await
            .ok();
        pg.execute_simple("CREATE SCHEMA qail_test")
            .await
            .expect("create schema");

        // ── Simple two-arg function ──
        pg.execute_simple(
            "CREATE FUNCTION qail_test.add(a int, b int) RETURNS int
             LANGUAGE sql IMMUTABLE AS $$ SELECT a + b $$",
        )
        .await
        .expect("create add");

        // ── Function with default ──
