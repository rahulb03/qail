//! Pool lifecycle: PgPoolInner, PgPool core (connect, maintain, close),
//! hot statement pre-prepare, and connection creation.

use super::ScopedPoolFuture;
use super::churn::{
    PoolStats, pool_churn_record_destroy, pool_churn_remaining_open, record_pool_connection_destroy,
};
use super::config::PoolConfig;
use super::connection::PoolSlot;
use super::connection::PooledConn;
use super::connection::PooledConnection;
use super::gss::*;
use super::levels::{LevelClaim, LevelHolders};
use crate::driver::{
    AstPipelineMode, AutoCountPath, AutoCountPlan, ConnectOptions, PgConnection, PgError, PgResult,
    is_ignorable_session_message, unexpected_backend_message,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;

/// Maximum number of hot statements to track globally.
pub(super) const MAX_HOT_STATEMENTS: usize = 32;

/// Inner pool state (shared across clones).
pub(super) struct PgPoolInner {
    pub(super) config: PoolConfig,
    pub(super) connections: Mutex<Vec<PooledConn>>,
    /// Shared slots: `max_connections` minus every nested reserve.
    pub(super) semaphore: Semaphore,
    /// Reserve `k` serves acquires at nesting level `k + 1`.
    pub(super) nested_semaphores: Vec<Semaphore>,
    pub(super) level_holders: LevelHolders,
    pub(super) closed: AtomicBool,
    pub(super) active_count: AtomicUsize,
    pub(super) total_created: AtomicUsize,
    pub(super) leaked_cleanup_inflight: AtomicUsize,
    /// Global registry of frequently-used prepared statements.
    /// Maps sql_hash → (stmt_name, sql_text).
    /// New connections pre-prepare these on checkout for instant cache hits.
    pub(super) hot_statements: std::sync::RwLock<std::collections::HashMap<u64, (String, String)>>,
}

pub(super) fn handle_hot_preprepare_message(
    msg: &crate::protocol::BackendMessage,
    parse_complete_count: &mut usize,
    error: &mut Option<PgError>,
) -> PgResult<bool> {
    match msg {
        crate::protocol::BackendMessage::ParseComplete => {
            *parse_complete_count += 1;
            Ok(false)
        }
        crate::protocol::BackendMessage::ErrorResponse(err) => {
            if error.is_none() {
                *error = Some(PgError::QueryServer(err.clone().into()));
            }
            Ok(false)
        }
        crate::protocol::BackendMessage::ReadyForQuery(_) => Ok(true),
        msg if is_ignorable_session_message(msg) => Ok(false),
        other => Err(unexpected_backend_message("pool hot pre-prepare", other)),
    }
}

fn evict_failed_hot_preprepare_entries(
    pool: &PgPoolInner,
    missing: &[(u64, String, String)],
) -> usize {
    let Ok(mut hot) = pool.hot_statements.write() else {
        return 0;
    };

    let mut evicted = 0usize;
    for (hash, _, _) in missing {
        if hot.remove(hash).is_some() {
            evicted += 1;
        }
    }
    evicted
}

impl PgPoolInner {
    /// The slots an acquire at `level` waits on. A `LevelClaim` never names a
    /// level above the reserves.
    pub(super) fn level_semaphore(&self, level: usize) -> &Semaphore {
        match level {
            0 => &self.semaphore,
            nested => &self.nested_semaphores[nested - 1],
        }
    }

    /// Free slots across the shared set and every reserve.
    pub(super) fn available_slots(&self) -> usize {
        self.semaphore.available_permits()
            + self
                .nested_semaphores
                .iter()
                .map(Semaphore::available_permits)
                .sum::<usize>()
    }

    /// Put a reset connection back in the idle queue, or destroy it.
    ///
    /// The slot is not touched here: the caller holds the connection's
    /// `PoolSlot` and drops it after this returns, so a return cancelled at
    /// the idle-queue lock still gives the slot back.
    pub(super) async fn return_connection(&self, mut conn: PgConnection, created_at: Instant) {
        // The scrub's UNLISTEN * clears only server-side listens. Notifications
        // already buffered client-side — including ones the server flushes
        // during the release round trip itself — must not be readable by the
        // next checkout.
        conn.notifications.clear();

        if conn.is_io_desynced() {
            tracing::warn!(
                host = %self.config.host,
                port = self.config.port,
                user = %self.config.user,
