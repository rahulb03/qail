use std::sync::Arc;

use super::super::database_url::load_rpc_allow_list;
use super::helpers::{
    build_pool, load_access_policy, load_event_engine, load_policy_engine, load_schema_registry,
    load_user_tenant_map, verify_schema_drift,
};
use super::{Gateway, StartupState};
use crate::error::GatewayError;
use crate::middleware::RateLimiter;

impl Gateway {
    pub(crate) async fn build_startup_state(&self) -> Result<StartupState, GatewayError> {
        let policy_engine = load_policy_engine(&self.config)?;
        let access_policy = load_access_policy(&self.config)?;
        let schema = load_schema_registry(&self.config)?;

        let cache_config = self.config.cache_config();
        tracing::info!(
            "Query cache: enabled={}, max_entries={}, ttl={}s",
            cache_config.enabled,
            cache_config.max_entries,
            cache_config.ttl.as_secs()
        );
        let cache = crate::cache::QueryCache::new(cache_config);

        let pool = build_pool(&self.config).await?;
        verify_schema_drift(
            &pool,
            &schema,
            self.config.statement_timeout_ms,
            self.config.lock_timeout_ms,
        )
        .await?;

        let event_engine = load_event_engine(&self.config)?;
        event_engine
            .ensure_durable_outbox(&pool)
            .await
            .map_err(|e| GatewayError::Database(format!("Webhook outbox init failed: {}", e)))?;
        event_engine.start_outbox_worker(pool.clone());

        let rate_limiter =
            RateLimiter::new(self.config.rate_limit_rate, self.config.rate_limit_burst);
        tracing::info!(
            "Rate limiter: {:.0} req/s, burst={}",
            self.config.rate_limit_rate,
            self.config.rate_limit_burst
        );

        let tenant_rate_limiter = RateLimiter::new(
            self.config.tenant_rate_limit_rate,
            self.config.tenant_rate_limit_burst,
        );
        tracing::info!(
            "Tenant rate limiter: {:.0} req/s/tenant, burst={}",
            self.config.tenant_rate_limit_rate,
            self.config.tenant_rate_limit_burst
        );

        let explain_config = self.config.explain_config();
        let explain_cache = qail_pg::explain::ExplainCache::new(explain_config.cache_ttl);
        tracing::info!(
            "EXPLAIN pre-check: mode={:?}, depth_threshold={}, max_cost={:.0}, max_rows={}",
            explain_config.mode,
            explain_config.depth_threshold,
            explain_config.max_total_cost,
            explain_config.max_plan_rows
        );

        let tenant_semaphore = Arc::new(crate::concurrency::TenantSemaphore::with_limits(
            self.config.max_concurrent_queries,
            self.config.max_tenants,
            std::time::Duration::from_secs(self.config.tenant_idle_timeout_secs),
        ));
        tenant_semaphore.start_sweeper();
        tracing::info!(
            "Tenant concurrency: {} queries/tenant, max {} tenants, {}s idle timeout",
            self.config.max_concurrent_queries,
            self.config.max_tenants,
            self.config.tenant_idle_timeout_secs
        );

        let db_backpressure = Arc::new(crate::db_backpressure::DbBackpressure::new(
            self.config.db_max_waiters_global,
            self.config.db_max_waiters_per_tenant,
            self.config.max_tenants,
        ));
        tracing::info!(
            "DB acquire backpressure: global_waiters={}, per_tenant_waiters={}, tracked_tenants_cap={}",
            self.config.db_max_waiters_global,
            self.config.db_max_waiters_per_tenant,
            self.config.max_tenants
        );

        let user_tenant_map = load_user_tenant_map(
            &pool,
            "startup_user_map",
            self.config.statement_timeout_ms,
            self.config.lock_timeout_ms,
        )
        .await?;

        #[cfg(feature = "qdrant")]
        let qdrant_pool = if let Some(ref qdrant_config) = self.config.qdrant {
            let core_qdrant = qdrant_config.to_core_config();
            let pool_config = qail_qdrant::PoolConfig::from_qail_config_ref(&core_qdrant);
            let pool = qail_qdrant::QdrantPool::new(pool_config)
                .await
                .map_err(|e| GatewayError::Database(format!("Qdrant pool init failed: {}", e)))?;
            tracing::info!(
                "Qdrant pool: max {} connections, tls={}, host={}",
                pool.max_connections(),
                qdrant_config.tls.unwrap_or(false),
                qdrant_config.grpc.as_deref().unwrap_or(&qdrant_config.url),
            );
            Some(pool)
        } else {
            tracing::info!("Qdrant: not configured (no [qdrant] section)");
            None
