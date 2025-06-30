use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use qail_core::ast::{Operator, Qail, Value as QailValue};
use qail_pg::{PgDriver, PgPool, PgRow, PooledConnection};
use qail_workflow::{
    WorkflowContext, WorkflowError, WorkflowLease, WorkflowOperation, WorkflowOperationStatus,
    WorkflowSideEffect, WorkflowSideEffectStatus,
};
use tokio::sync::Mutex;

use crate::tables::PgWorkflowTables;
use crate::util::{
    STATUS_COMPLETED, STATUS_FAILED, STATUS_STARTED, deadline_after, deadline_from_duration,
    excluded, finish_pool_connection, finish_pool_tx, finish_tx, is_duplicate, is_stale_timestamp,
    json_error, missing_started_row, operation_kind_text, option_string, optional_json, pg_error,
    required_string, timestamp,
};

#[derive(Clone)]
enum PgWorkflowBackend {
    Driver(Arc<Mutex<PgDriver>>),
    Pool(PgPool),
}

// async_trait marks each boxed future #[must_use]; clippy 1.99 already
// counts the boxed future as must_use and denies the pair.
#[allow(clippy::double_must_use)]
#[async_trait]
trait PgWorkflowConnection: Send {
    async fn execute_ast(&mut self, cmd: &Qail) -> qail_pg::PgResult<u64>;
    async fn fetch_all_ast(&mut self, cmd: &Qail) -> qail_pg::PgResult<Vec<PgRow>>;
}

#[async_trait]
impl PgWorkflowConnection for PgDriver {
    async fn execute_ast(&mut self, cmd: &Qail) -> qail_pg::PgResult<u64> {
        self.execute(cmd).await
    }

    async fn fetch_all_ast(&mut self, cmd: &Qail) -> qail_pg::PgResult<Vec<PgRow>> {
        self.fetch_all(cmd).await
    }
}

#[async_trait]
impl PgWorkflowConnection for PooledConnection {
    async fn execute_ast(&mut self, cmd: &Qail) -> qail_pg::PgResult<u64> {
        self.execute(cmd).await
    }

    async fn fetch_all_ast(&mut self, cmd: &Qail) -> qail_pg::PgResult<Vec<PgRow>> {
        self.fetch_all_uncached(cmd).await
    }
}

/// PostgreSQL workflow storage using either a single `PgDriver` or a `PgPool`.
#[derive(Clone)]
pub struct PgWorkflowStore {
    backend: PgWorkflowBackend,
    tables: PgWorkflowTables,
    timeout_claim_ttl: Duration,
    in_progress_ttl: Duration,
}

impl PgWorkflowStore {
    /// Create a store around an existing driver.
    pub fn new(driver: PgDriver) -> Self {
        Self::from_shared(Arc::new(Mutex::new(driver)))
    }

    /// Create a store around a shared driver handle.
    pub fn from_shared(driver: Arc<Mutex<PgDriver>>) -> Self {
        Self {
            backend: PgWorkflowBackend::Driver(driver),
            tables: PgWorkflowTables::default(),
            timeout_claim_ttl: Duration::from_secs(60),
            in_progress_ttl: Duration::from_secs(3600),
        }
    }

    /// Create a store around an existing PostgreSQL connection pool.
    ///
    /// The store uses raw pooled connections because workflow ledger tables are
    /// internal runtime state, not tenant-scoped application data.
    pub fn from_pool(pool: PgPool) -> Self {
        Self {
            backend: PgWorkflowBackend::Pool(pool),
            tables: PgWorkflowTables::default(),
            timeout_claim_ttl: Duration::from_secs(60),
            in_progress_ttl: Duration::from_secs(3600),
        }
    }

    /// Connect a store from a PostgreSQL URL.
    pub async fn connect_url(url: &str) -> Result<Self, WorkflowError> {
        let driver = PgDriver::connect_url(url).await.map_err(pg_error)?;
        Ok(Self::new(driver))
    }

    /// Override storage table names.
    pub fn with_tables(mut self, tables: PgWorkflowTables) -> Self {
        self.tables = tables;
        self
    }

    /// Override how long a timeout drain claim should be held.
    pub fn with_timeout_claim_ttl(mut self, ttl: Duration) -> Self {
        self.timeout_claim_ttl = ttl;
        self
    }

