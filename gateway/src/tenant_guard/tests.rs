use super::*;
use crate::GatewayState;
use crate::cache::QueryCache;
use crate::concurrency::TenantSemaphore;
use crate::config::GatewayConfig;
use crate::event::EventTriggerEngine;
use crate::middleware::{QueryAllowList, QueryComplexityGuard, RateLimiter};
use crate::policy::PolicyEngine;
use crate::schema::SchemaRegistry;
use jsonwebtoken::Algorithm;
use metrics_exporter_prometheus::PrometheusBuilder;
use qail_pg::{PgPool, PoolConfig};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

async fn build_tenant_guard_state() -> GatewayState {
    let config = GatewayConfig {
        tenant_column: "tenant_id".to_string(),
        ..GatewayConfig::default()
    };

    let pool = PgPool::connect(
        PoolConfig::new_dev("127.0.0.1", 5432, "qail", "qail")
            .min_connections(0)
            .max_connections(1)
            .connect_timeout(Duration::from_millis(25))
            .acquire_timeout(Duration::from_millis(25)),
    )
    .await
    .expect("pool should initialize lazily with min_connections=0");

    let mut schema = SchemaRegistry::new();
    schema
        .load_from_qail_str(
            r#"
table orders {
id uuid primary_key
tenant_id text not_null
total integer
}

table source_orders {
id uuid primary_key
tenant_id text not_null
total integer
}
        "#,
        )
        .expect("test schema loads");

    let explain_config = config.explain_config();
    let explain_cache = qail_pg::explain::ExplainCache::new(explain_config.cache_ttl);
    let tenant_semaphore = Arc::new(TenantSemaphore::with_limits(
        config.max_concurrent_queries,
        config.max_tenants,
        Duration::from_secs(config.tenant_idle_timeout_secs),
    ));
    let db_backpressure = Arc::new(crate::db_backpressure::DbBackpressure::new(
        config.db_max_waiters_global,
        config.db_max_waiters_per_tenant,
        config.max_tenants,
    ));
    let prometheus_handle = {
        let recorder = PrometheusBuilder::new().build_recorder();
        Arc::new(recorder.handle())
    };
    let txn_max = if config.txn_max_sessions > 0 {
        config.txn_max_sessions
    } else {
        std::cmp::max(pool.max_connections() / 2, 2)
    };

    GatewayState {
        pool,
        policy_engine: PolicyEngine::new(),
        access_policy: None,
        event_engine: EventTriggerEngine::new(),
        schema,
        cache: QueryCache::new(config.cache_config()),
        config: config.clone(),
        rate_limiter: RateLimiter::new(config.rate_limit_rate, config.rate_limit_burst),
        tenant_rate_limiter: RateLimiter::new(
            config.tenant_rate_limit_rate,
            config.tenant_rate_limit_burst,
        ),
        explain_cache,
        explain_config,
        tenant_semaphore,
        db_backpressure,
        user_tenant_map: Arc::new(RwLock::new(HashMap::new())),
        #[cfg(feature = "qdrant")]
        qdrant_pool: None,
        prometheus_handle,
        complexity_guard: QueryComplexityGuard::new(
            config.max_query_depth,
            config.max_query_filters,
            config.max_query_joins,
        ),
        allow_list: QueryAllowList::new(),
        rpc_allow_list: None,
        rpc_signature_cache: moka::sync::Cache::builder()
            .max_capacity(64)
            .time_to_live(Duration::from_secs(60))
            .build(),
        parse_cache: moka::sync::Cache::builder()
            .max_capacity(64)
            .time_to_live(Duration::from_secs(60))
            .build(),
        idempotency_store: crate::idempotency::IdempotencyStore::production(),
        jwks_store: None,
        jwt_allowed_algorithms: Vec::<Algorithm>::new(),
        blocked_tables: HashSet::new(),
        allowed_tables: HashSet::new(),
        transaction_manager: Arc::new(crate::transaction::TransactionSessionManager::new(
            txn_max,
            config.txn_session_timeout_secs,
            config.txn_max_lifetime_secs,
            config.txn_max_statements_per_session,
        )),
    }
}

fn tenant_auth() -> crate::auth::AuthContext {
    crate::auth::AuthContext {
        user_id: "user-1".to_string(),
        role: "operator".to_string(),
        tenant_id: Some("tenant-1".to_string()),
        claims: HashMap::new(),
    }
}

#[test]
fn clean_response_no_violations() {
    let rows = vec![
        json!({"id": 1, "operator_id": "op-123", "name": "Order A"}),
        json!({"id": 2, "operator_id": "op-123", "name": "Order B"}),
    ];
    assert!(verify_tenant_boundary(&rows, "op-123", "operator_id", "orders", "GET").is_ok());
}

#[test]
fn cross_tenant_violation_detected() {
    let rows = vec![
        json!({"id": 1, "operator_id": "op-123", "name": "Order A"}),
        json!({"id": 2, "operator_id": "op-EVIL", "name": "Leaked!"}),
        json!({"id": 3, "operator_id": "op-123", "name": "Order C"}),
    ];
    let err = verify_tenant_boundary(&rows, "op-123", "operator_id", "orders", "GET").unwrap_err();
    assert_eq!(err.violation_count, 1);
}

#[test]
fn all_rows_wrong_tenant() {
    let rows = vec![
        json!({"id": 1, "operator_id": "op-EVIL"}),
        json!({"id": 2, "operator_id": "op-EVIL"}),
    ];
    let err = verify_tenant_boundary(&rows, "op-123", "operator_id", "orders", "GET").unwrap_err();
    assert_eq!(err.violation_count, 2);
}

#[test]
fn rows_without_operator_id_are_violations() {
    let rows = vec![
        json!({"id": 1, "name": "No operator_id here"}),
        json!({"id": 2, "count": 42}),
    ];
    let err =
        verify_tenant_boundary(&rows, "op-123", "operator_id", "aggregate", "GET").unwrap_err();
    assert_eq!(err.violation_count, 2);
}

#[test]
fn null_operator_id_is_violation_for_tenant_scope() {
    let rows = vec![json!({"id": 1, "operator_id": null, "name": "System row"})];
    let err = verify_tenant_boundary(&rows, "op-123", "operator_id", "settings", "GET")
        .expect_err("tenant-scoped verifier must reject NULL tenant rows");
    assert_eq!(err.violation_count, 1);
}

#[test]
fn non_object_rows_are_violations() {
    let rows = vec![json!("not a row")];
    let err = verify_tenant_boundary(&rows, "op-123", "operator_id", "orders", "GET").unwrap_err();
    assert_eq!(err.violation_count, 1);
}

#[test]
fn ensure_tenant_column_projected_appends_missing_projection() {
    let mut cmd = qail_core::ast::Qail::get("orders").columns(["id", "total"]);
    let injected = ensure_tenant_column_projected(&mut cmd, "operator_id").unwrap();

    assert!(injected);
    assert!(cmd.columns.iter().any(|expr| {
        matches!(expr, qail_core::ast::Expr::Named(name) if name == "operator_id")
    }));
}

#[test]
fn ensure_tenant_column_projected_leaves_star_projection() {
    let mut cmd = qail_core::ast::Qail::get("orders").select_all();
    let injected = ensure_tenant_column_projected(&mut cmd, "operator_id").unwrap();

    assert!(!injected);
    assert_eq!(cmd.columns.len(), 1);
}

#[test]
