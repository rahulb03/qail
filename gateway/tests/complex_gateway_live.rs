//! Complex live PostgreSQL gateway coverage for branch overlay and RPC fallback.
//!
//! Run:
//!   QAIL_GATEWAY_COMPLEX_DATABASE_URL="postgres://postgres:postgres@127.0.0.1:55433/postgres" \
//!     cargo test -p qail-gateway --test complex_gateway_live -- --ignored --nocapture

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, request::Builder};
use qail_core::ast::{Operator, Qail, Value as QailValue};
use qail_gateway::{GatewayConfig, GatewayState, create_router};
use qail_pg::{PgDriver, PgPool, PoolConfig};
use serde_json::{Value, json};
use tower::util::ServiceExt;
use url::Url;
use uuid::Uuid;

fn database_url() -> String {
    std::env::var("QAIL_GATEWAY_COMPLEX_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| "postgres://postgres:postgres@127.0.0.1:55433/postgres".to_string())
}

fn pool_config_from_database_url(database_url: &str) -> PoolConfig {
    let parsed = Url::parse(database_url).expect("valid database URL");
    let host = parsed.host_str().expect("database host");
    let port = parsed.port().unwrap_or(5432);
    let user = if parsed.username().is_empty() {
        "postgres"
    } else {
        parsed.username()
    };
    let database = parsed.path().trim_start_matches('/');
    assert!(!database.is_empty(), "database name required");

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

fn unique_name(prefix: &str) -> String {
    format!("{}_{}", prefix, Uuid::new_v4().simple())
}

fn admin_request(builder: Builder) -> Builder {
    builder
        .header("x-user-id", "complex-live-admin")
        .header("x-user-role", "administrator")
}

async fn response_json(response: axum::response::Response) -> Value {
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read response body");
    if body.is_empty() {
        return Value::Null;
    }
    serde_json::from_slice(&body).expect("valid JSON response")
}

async fn request_json(
    app: axum::Router,
    builder: Builder,
    body: impl Into<Body>,
) -> (StatusCode, Value) {
    let response = app
        .oneshot(builder.body(body.into()).expect("request body"))
        .await
        .expect("router response");
    let status = response.status();
    let body = response_json(response).await;
    (status, body)
}

fn write_schema(table: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "qail_complex_gateway_schema_{}_{}.qail",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    std::fs::write(
        &path,
        format!(
            r#"
table {table} {{
  id text primary_key
  name text not_null
  tenant_id text
