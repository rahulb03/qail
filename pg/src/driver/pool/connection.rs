//! Pooled connection wrapper: struct, accessors, RLS cleanup, transaction control,
//! COPY export, pipeline, LISTEN/NOTIFY delegation, and Drop.

use super::churn::{
    decrement_active_count_saturating, pool_churn_record_destroy, record_pool_connection_destroy,
};
use super::levels::LevelClaim;
use super::lifecycle::{PgPoolInner, reset_with_timeout};
use crate::driver::{PgConnection, PgError, PgResult};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// A pooled connection with creation timestamp for idle tracking.
pub(super) struct PooledConn {
    pub(super) conn: PgConnection,
    pub(super) created_at: Instant,
    pub(super) last_used: Instant,
}

/// One checked-out pool slot: a semaphore permit plus one `active_count`.
///
/// Dropping it gives both back, so every path that ends a checkout — a
/// finished release, a destroyed connection, or a future cancelled at an
/// await — returns the slot exactly once.
pub(super) struct PoolSlot {
    pool: Arc<PgPoolInner>,
    /// Which slot set the permit came from; its own drop (after this
    /// slot's) removes the task's level registration.
    claim: LevelClaim,
}

impl PoolSlot {
    /// Detach `permit`, taken at `claim`'s level, into a slot owned by the
    /// checked-out connection.
    pub(super) fn checkout(
        pool: &Arc<PgPoolInner>,
        permit: tokio::sync::SemaphorePermit<'_>,
        claim: LevelClaim,
    ) -> Self {
        pool.active_count.fetch_add(1, Ordering::Relaxed);
        permit.forget();
        Self {
            pool: Arc::clone(pool),
            claim,
        }
    }
}

impl Drop for PoolSlot {
    fn drop(&mut self) {
        decrement_active_count_saturating(&self.pool.active_count);
        self.pool.level_semaphore(self.claim.level).add_permits(1);
    }
}

/// A pooled connection handle.
///
/// Use [`PooledConnection::release`] for deterministic reset+return behavior.
/// If dropped without `release()`, the pool performs best-effort bounded async
/// cleanup; on any uncertainty it destroys the connection (fail-closed).
pub struct PooledConnection {
    pub(super) conn: Option<PgConnection>,
    /// Held from checkout until the connection is back in the idle queue or
    /// destroyed. `conn` taken with the slot still here means a release was
    /// cancelled mid-flight; `Drop` reports it and the slot goes back.
    pub(super) slot: Option<PoolSlot>,
    pub(super) pool: Arc<PgPoolInner>,
    pub(super) rls_dirty: bool,
    pub(super) created_at: Instant,
}

impl PooledConnection {
    /// Get a reference to the underlying connection, returning an error
    /// if the connection has already been released.
    pub(super) fn conn_ref(&self) -> PgResult<&PgConnection> {
        self.conn
            .as_ref()
            .ok_or_else(|| PgError::Connection("Connection already released back to pool".into()))
    }

    /// Get a mutable reference to the underlying connection, returning an error
    /// if the connection has already been released.
    pub(super) fn conn_mut(&mut self) -> PgResult<&mut PgConnection> {
        self.conn
            .as_mut()
            .ok_or_else(|| PgError::Connection("Connection already released back to pool".into()))
    }

    /// Get a shared reference to the underlying connection.
    ///
    /// Returns an error if the connection has already been released.
    pub fn get(&self) -> PgResult<&PgConnection> {
        self.conn_ref()
    }

    /// Get a mutable reference to the underlying connection.
    ///
    /// Returns an error if the connection has already been released.
    pub fn get_mut(&mut self) -> PgResult<&mut PgConnection> {
        self.conn_mut()
    }

    /// Get a token to cancel the currently running query.
    pub fn cancel_token(&self) -> PgResult<crate::driver::CancelToken> {
        let conn = self.conn_ref()?;
        let (process_id, secret_key_bytes) = conn.get_cancel_key_bytes();
        Ok(crate::driver::CancelToken {
            host: self.pool.config.host.clone(),
            port: self.pool.config.port,
            process_id,
            secret_key_bytes: secret_key_bytes.to_vec(),
        })
    }

    fn reject_outer_transaction_control_in_rls(&self, operation: &str) -> PgResult<()> {
        if self.rls_dirty {
            return Err(PgError::Connection(format!(
                "{operation} is not allowed on an RLS-bound pooled connection; \
                 use savepoint(), rollback_to(), and release_savepoint() for nested work, \
                 then release() to close the pool-managed RLS transaction"
            )));
        }
        Ok(())
    }

    /// Run the reset and return the connection to the pool. `Some(tags)`:
    /// the reset's CommandComplete tags; `None`: the connection was already
    /// gone and nothing ran.
    ///
    /// The slot stays in `self` across both awaits. A caller that drops this
    /// future there (client disconnect, an outer timeout) destroys the
    /// half-reset connection and `Drop` gives the slot back. Taking the slot
    /// out before an await would lose it for the life of the pool.
    async fn finish_with_reset(
        mut self,
        reset_sql: &'static str,
        operation: &'static str,
        failure_reason: &'static str,
    ) -> PgResult<Option<Vec<String>>> {
        let Some(mut conn) = self.conn.take() else {
            self.slot = None;
            return Ok(None);
        };

        if conn.is_io_desynced() {
            tracing::warn!(
                host = %self.pool.config.host,
                port = self.pool.config.port,
                user = %self.pool.config.user,
                db = %self.pool.config.database,
                "pool_release_desynced: dropping connection due to prior I/O/protocol desync"
            );
            drop(conn);
            self.slot = None;
            pool_churn_record_destroy(&self.pool.config, "release_desynced");
            return Err(PgError::Connection(
                "connection is protocol-desynced; dropped instead of returning to pool".into(),
            ));
        }

        let reset_timeout = self.pool.config.connect_timeout;
        let tags = match reset_with_timeout(&mut conn, reset_sql, reset_timeout, operation).await {
            Ok(tags) => tags,
            Err(e) => {
                tracing::error!(
                    host = %self.pool.config.host,
                    port = self.pool.config.port,
                    user = %self.pool.config.user,
                    db = %self.pool.config.database,
                    timeout_ms = reset_timeout.as_millis() as u64,
                    error = %e,
                    "pool_release_failed: reset failed; dropping connection to prevent state leak"
                );
                drop(conn);
                self.slot = None;
                pool_churn_record_destroy(&self.pool.config, failure_reason);
                return Err(e);
            }
        };

        self.pool.return_connection(conn, self.created_at).await;
        // The connection is idle again (or destroyed); only now may a waiter
        // take the slot.
        self.slot = None;
        Ok(Some(tags))
    }

    /// Deterministic connection cleanup and pool return.
    ///
    /// This is the **correct** way to return a connection to the pool.
    /// ROLLBACKs raw pooled connections and COMMITs RLS-scoped connections
    /// where transaction-local RLS session variables must be reset. Prepared
    /// statement caches remain intact.
    ///
    /// If cleanup fails, the connection is destroyed (not returned to pool).
    ///
    /// # Usage
    /// ```ignore
    /// let mut conn = pool.acquire_with_rls(ctx).await?;
    /// let result = conn.fetch_all_cached(&cmd).await;
    /// conn.release().await; // COMMIT + return to pool
    /// result
    /// ```
    ///
    /// A COMMIT the server answers with `ROLLBACK` is logged at warn as
    /// `pool_release_rolled_back`, with the location of this call; reset
    /// failures are logged where they happen. The same line follows a caller
    /// that returned the failed statement's error and then released, so it
    /// names the call site rather than proving lost writes. Use
    /// [`Self::release_checked`] when the caller acts on whether the writes
    /// were kept.
    #[track_caller]
    pub fn release(self) -> impl Future<Output = ()> + Send {
        // Read before the future: inside it, the location is this file's.
        let caller = std::panic::Location::caller();
        async move {
            let pool = Arc::clone(&self.pool);
            let Ok(Some(tags)) = self.reset_for_release().await else {
                return;
            };
            if let Err(e) = crate::driver::transaction::commit_outcome(&tags, "pool release COMMIT")
            {
                tracing::warn!(
                    host = %pool.config.host,
                    port = pool.config.port,
                    user = %pool.config.user,
