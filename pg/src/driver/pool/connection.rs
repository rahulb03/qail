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
