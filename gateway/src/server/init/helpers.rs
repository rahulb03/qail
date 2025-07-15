use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::RwLock;

use super::super::database_url::parse_database_url;
use crate::config::GatewayConfig;
use crate::error::GatewayError;
use crate::event::EventTriggerEngine;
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
        let path = canonical.to_str().unwrap_or(schema_path);
        schema.load_from_file(path)?;

        // Standalone gateway IS the application boundary: declare the AST
        // scope registries here. The embedded constructor deliberately does
        // not — the host binary decides whether `.with_rls()` injects.
        let content = qail_core::schema_source::read_qail_schema_source(path)
            .map_err(|e| GatewayError::Schema(format!("Failed to read schema: {}", e)))?;
        let parsed = qail_core::migrate::parse_qail(&content)
            .map_err(|e| GatewayError::Schema(format!("Failed to parse .qail schema: {}", e)))?;
        match qail_core::rls::init_scope_registries(&parsed) {
            Ok(scopes) => tracing::info!(
                "RLS scope registries: {} tenant-scoped, {} owner-scoped tables",
                scopes.tenant,
                scopes.owner
            ),
            // A schema with no tenant_id / owner tables is legitimate for a
            // gateway (it never calls `.with_rls()` itself); declare that
            // explicitly rather than leaving the process undeclared.
            Err(qail_core::rls::ScopeInitError::NoScopedTables) => {
                qail_core::rls::declare_no_scoped_tables(
                    "gateway schema.qail declares no tenant_id or owner tables",
                )
                .map_err(|e| GatewayError::Config(format!("RLS scope registries: {}", e)))?;
                tracing::warn!(
                    "RLS scope registries: schema declares no tenant- or owner-scoped tables; AST injection is a no-op"
                );
            }
            Err(e) => {
                return Err(GatewayError::Config(format!("RLS scope registries: {}", e)));
            }
        }
    }
    Ok(schema)
}

pub(super) async fn build_pool(config: &GatewayConfig) -> Result<PgPool, GatewayError> {
    tracing::info!("Creating connection pool...");
    let mut pool_config = parse_database_url(&config.database_url, config)?;

    if let Ok(min) = std::env::var("POOL_MIN_CONNECTIONS") {
        let n = parse_pool_size_override("POOL_MIN_CONNECTIONS", &min)?;
        pool_config = pool_config.min_connections(n);
    }
    if let Ok(max) = std::env::var("POOL_MAX_CONNECTIONS") {
        let n = parse_pool_size_override("POOL_MAX_CONNECTIONS", &max)?;
        pool_config = pool_config.max_connections(n);
    }
    validate_pool_size_bounds(pool_config.min_connections, pool_config.max_connections)?;

    let pool = PgPool::connect(pool_config)
        .await
        .map_err(|e| GatewayError::Database(e.to_string()))?;

    let stats = pool.stats().await;
    tracing::info!(
