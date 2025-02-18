//! DB acquire backpressure guard.
//!
//! Caps waiting acquires globally and per tenant to prevent queue blow-up
//! under overload and return deterministic 503 shedding.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use qail_pg::{PgError, PooledConnection};

use crate::auth::AuthContext;
use crate::middleware::ApiError;

mod state;

pub(crate) const POOL_BACKPRESSURE_MSG_GLOBAL: &str = "Database acquire queue is saturated";
pub(crate) const POOL_BACKPRESSURE_MSG_TENANT: &str = "Tenant database acquire queue is saturated";
pub(crate) const POOL_BACKPRESSURE_MSG_TENANT_MAP: &str =
    "Database queue tenant-tracker is saturated";

/// Translate a pool-backpressure message into stable response-header metadata.
pub(crate) fn backpressure_response_metadata(message: &str) -> (&'static str, &'static str, u64) {
    match message {
        POOL_BACKPRESSURE_MSG_GLOBAL => ("global", "global_waiters_exceeded", 1),
        POOL_BACKPRESSURE_MSG_TENANT => ("tenant", "tenant_waiters_exceeded", 1),
        POOL_BACKPRESSURE_MSG_TENANT_MAP => ("tenant_map", "tenant_tracker_saturated", 1),
        _ => ("unknown", "queue_saturated", 1),
    }
}

#[derive(Debug)]
pub struct DbBackpressure {
    max_waiters_global: usize,
    max_waiters_per_tenant: usize,
    max_tracked_tenants: usize,
    global_waiters: AtomicUsize,
    per_tenant_waiters: Mutex<HashMap<String, usize>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RejectReason {
    Global,
    Tenant,
    TenantMapSaturated,
}

impl DbBackpressure {
    pub fn new(
        max_waiters_global: usize,
        max_waiters_per_tenant: usize,
        max_tracked_tenants: usize,
    ) -> Self {
        Self {
            max_waiters_global,
            max_waiters_per_tenant,
            max_tracked_tenants,
            global_waiters: AtomicUsize::new(0),
            per_tenant_waiters: Mutex::new(HashMap::new()),
        }
    }

    fn enabled(&self) -> bool {
        self.max_waiters_global > 0 && self.max_waiters_per_tenant > 0
    }

    fn tracked_tenants_len(&self) -> usize {
        let guard = self
            .per_tenant_waiters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.len()
    }

    fn enter(self: &Arc<Self>, tenant_key: &str) -> Result<DbWaitPermit, RejectReason> {
        if !self.enabled() {
            return Ok(DbWaitPermit {
                owner: None,
                tenant_key: String::new(),
            });
        }

        let global_now = self.global_waiters.fetch_add(1, Ordering::Relaxed) + 1;
        if global_now > self.max_waiters_global {
            self.global_waiters.fetch_sub(1, Ordering::Relaxed);
            crate::metrics::record_db_waiters(
                self.global_waiters.load(Ordering::Relaxed),
                self.tracked_tenants_len(),
            );
            return Err(RejectReason::Global);
        }

        let mut tenants = self
            .per_tenant_waiters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(waiters) = tenants.get_mut(tenant_key) {
            if *waiters >= self.max_waiters_per_tenant {
                drop(tenants);
                self.global_waiters.fetch_sub(1, Ordering::Relaxed);
                crate::metrics::record_db_waiters(
                    self.global_waiters.load(Ordering::Relaxed),
                    self.tracked_tenants_len(),
                );
                return Err(RejectReason::Tenant);
