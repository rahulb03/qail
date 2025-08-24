use super::*;
use crate::GatewayState;
use crate::cache::QueryCache;
use crate::concurrency::TenantSemaphore;
use crate::config::GatewayConfig;
use crate::event::EventTriggerEngine;
use crate::middleware::{QueryAllowList, QueryComplexityGuard, RateLimiter};
use crate::policy::PolicyEngine;
use crate::schema::SchemaRegistry;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use axum::routing::post;
use jsonwebtoken::Algorithm;
use metrics_exporter_prometheus::PrometheusBuilder;
use qail_pg::{PgPool, PoolConfig};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tower::util::ServiceExt;

#[test]
fn test_reject_ddl_allows_dml() {
    let cmd = qail_core::ast::Qail::get("users");
    assert!(reject_ddl_in_transaction(&cmd).is_ok());

    let cmd = qail_core::ast::Qail::add("users")
        .columns(["name"])
        .values(["Alice"]);
    assert!(reject_ddl_in_transaction(&cmd).is_ok());

    let cmd = qail_core::ast::Qail::set("users")
        .columns(["name"])
        .values(["Bob"]);
    assert!(reject_ddl_in_transaction(&cmd).is_ok());

    let cmd = qail_core::ast::Qail::del("users");
    assert!(reject_ddl_in_transaction(&cmd).is_ok());

    let cmd = qail_core::ast::Qail::merge_into("users")
        .using_table_as("staging_users", "s")
        .merge_on_column("users.id", qail_core::ast::Operator::Eq, "s.id")
        .when_matched_update(&[("name", qail_core::ast::Expr::Named("s.name".into()))]);
    assert!(reject_ddl_in_transaction(&cmd).is_ok());
}

#[test]
fn test_reject_ddl_blocks_ddl() {
    use qail_core::ast::{Action, Qail};
    let mut cmd = Qail::get("users");
    cmd.action = Action::Make;
    assert!(reject_ddl_in_transaction(&cmd).is_err());

    cmd.action = Action::Truncate;
    assert!(reject_ddl_in_transaction(&cmd).is_err());
}

#[test]
fn test_reject_ddl_blocks_nested_unsupported_actions() {
    use qail_core::ast::{Expr, MergeSource, Qail, SetOp};

    let cmd = Qail::get("safe").with("safe", Qail::export("orders"));
    assert!(reject_ddl_in_transaction(&cmd).is_err());

    let mut cmd = Qail::add("audit_log");
    cmd.source_query = Some(Box::new(Qail::export("orders")));
    assert!(reject_ddl_in_transaction(&cmd).is_err());

    let mut cmd = Qail::get("orders");
    cmd.set_ops
        .push((SetOp::UnionAll, Box::new(Qail::export("archived_orders"))));
    assert!(reject_ddl_in_transaction(&cmd).is_err());

    let mut cmd = Qail::get("orders");
    cmd.columns.push(Expr::Subquery {
        query: Box::new(Qail::export("orders")),
        alias: Some("exported".to_string()),
    });
    assert!(reject_ddl_in_transaction(&cmd).is_err());

    let mut cmd = Qail::merge_into("users")
        .using_query_as(Qail::get("staging_users"), "s")
        .merge_on_column("users.id", qail_core::ast::Operator::Eq, "s.id")
        .when_matched_update(&[("name", Expr::Named("s.name".into()))]);
    if let Some(merge) = &mut cmd.merge {
        merge.source = MergeSource::Query {
            query: Box::new(Qail::export("staging_users")),
            alias: Some("s".to_string()),
        };
    }
    assert!(reject_ddl_in_transaction(&cmd).is_err());
}

#[test]
fn test_savepoint_name_validation() {
    // Valid names
    assert!(
        "sp1"
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    );
    assert!(
        "my_savepoint"
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    );

    // Invalid names
    assert!(
        !"sp;DROP"
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    );
    assert!(
        !"sp name"
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    );
    assert!(
        !"spé"
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    );
}

async fn build_test_state(config: GatewayConfig) -> Arc<GatewayState> {
    let pool = PgPool::connect(
        PoolConfig::new_dev("127.0.0.1", 5432, "qail", "qail")
            .min_connections(0)
            .max_connections(1)
            .connect_timeout(Duration::from_millis(25))
