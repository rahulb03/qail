use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use metrics_exporter_prometheus::PrometheusHandle;
use tokio::sync::RwLock;

use super::super::database_url::load_rpc_allow_list;
use crate::config::GatewayConfig;
use crate::error::GatewayError;
use crate::event::EventTriggerEngine;
use crate::middleware::QueryAllowList;
use crate::policy::PolicyEngine;
use crate::schema::SchemaRegistry;
use qail_pg::PgPool;

pub(super) fn load_access_policy(
    config: &GatewayConfig,
) -> Result<Option<Arc<qail_core::access::AccessPolicy>>, GatewayError> {
    let Some(policy_path) = config.access_policy_path.as_ref() else {
        return Ok(None);
    };

    let canonical = crate::config::validate_config_path(policy_path, config.config_root.as_deref())
        .map_err(GatewayError::Config)?;
    tracing::info!("Loading native access policy from: {}", canonical.display());
    let policy = qail_core::access::AccessPolicy::load_from_path(&canonical).map_err(|e| {
        GatewayError::Config(format!(
            "Failed to load native access policy from '{}': {}",
            canonical.display(),
            e
        ))
    })?;
    Ok(Some(Arc::new(policy)))
}

pub(super) fn load_policy_engine(config: &GatewayConfig) -> Result<PolicyEngine, GatewayError> {
    let mut policy_engine = PolicyEngine::new();
    if let Some(ref policy_path) = config.policy_path {
        let canonical =
            crate::config::validate_config_path(policy_path, config.config_root.as_deref())
                .map_err(GatewayError::Config)?;
        tracing::info!("Loading policies from: {}", canonical.display());
        policy_engine.load_from_file(canonical.to_str().unwrap_or(policy_path))?;
    }
    Ok(policy_engine)
}

pub(super) fn load_schema_registry(config: &GatewayConfig) -> Result<SchemaRegistry, GatewayError> {
    let mut schema = SchemaRegistry::new();
    if let Some(ref schema_path) = config.schema_path {
        let canonical =
            crate::config::validate_config_path(schema_path, config.config_root.as_deref())
                .map_err(GatewayError::Config)?;
        tracing::info!("Loading schema from: {}", canonical.display());
        schema.load_from_file(canonical.to_str().unwrap_or(schema_path))?;
    }
    Ok(schema)
}

pub(super) async fn verify_schema_drift(
    pool: &PgPool,
    schema: &SchemaRegistry,
    statement_timeout_ms: u32,
    lock_timeout_ms: u32,
) -> Result<(), GatewayError> {
    if schema.table_names().is_empty() {
        return Ok(());
    }

    let mut conn = pool
        .acquire_with_rls_timeouts(
            qail_core::rls::RlsContext::empty(),
            statement_timeout_ms,
            lock_timeout_ms,
        )
        .await
        .map_err(|e| {
            GatewayError::Database(format!("Schema verification connection failed: {}", e))
        })?;
    let cmd = qail_core::ast::Qail::get("information_schema.tables")
        .columns(["table_name"])
        .eq(
            "table_schema",
            qail_core::ast::Value::String("public".into()),
        );
    match conn.fetch_all_uncached(&cmd).await {
        Ok(rows) => {
            let db_tables: HashSet<String> = rows
                .iter()
                .filter_map(|row| {
                    row.try_get_by_name::<String>("table_name")
                        .ok()
                        .or_else(|| row.get_string(0))
                })
                .collect();
            let mut missing = Vec::new();
            for table in schema.table_names() {
                if !db_tables.contains(table) {
                    missing.push(table.to_string());
                }
            }
            if !missing.is_empty() {
                let msg = format!(
                    "Schema drift detected! {} table(s) missing from database: {}",
                    missing.len(),
                    missing.join(", ")
                );
                tracing::error!("{}", msg);
                conn.release().await;
                return Err(GatewayError::Config(msg));
            }
            tracing::info!(
                "Schema verified: {} tables match ({} in DB)",
                schema.table_names().len(),
                db_tables.len()
            );
        }
        Err(e) => {
            let msg = format!("Schema verification query failed: {}", e);
            tracing::error!("{}", msg);
            let _ = conn.rollback_and_release().await;
            return Err(GatewayError::Database(msg));
        }
    }
    conn.release().await;
    Ok(())
}

pub(super) fn load_event_engine(
    config: &GatewayConfig,
) -> Result<EventTriggerEngine, GatewayError> {
    let mut event_engine = EventTriggerEngine::new();
    if let Some(ref events_path) = config.events_path {
        let canonical =
            crate::config::validate_config_path(events_path, config.config_root.as_deref())
                .map_err(GatewayError::Config)?;
        event_engine
            .load_from_file(canonical.to_str().unwrap_or(events_path))
            .map_err(GatewayError::Config)?;
    }
    Ok(event_engine)
}

pub(super) async fn load_user_tenant_map(
    pool: &PgPool,
    statement_timeout_ms: u32,
    lock_timeout_ms: u32,
) -> Result<Arc<RwLock<HashMap<String, String>>>, GatewayError> {
    // Legacy variable/function name kept to avoid wide call-site churn.
