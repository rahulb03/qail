//! High-performance pipelining methods for PostgreSQL connection.
//!
//!
//! Performance hierarchy (fastest to slowest):
//! 1. `pipeline_execute_count_ast_cached` - Parse once, Bind+Execute many (275k q/s)
//! 2. `pipeline_execute_count_simple_wire` - Pre-encoded simple query
//! 3. `pipeline_execute_count_wire` - Pre-encoded extended query
//! 4. `pipeline_execute_count_simple_ast` - Simple query protocol (~99k q/s)
//! 5. `pipeline_execute_count_ast_oneshot` - Fast extended query, count only
//! 6. `pipeline_execute_rows_ast` - Full results collection
//! 7. `query_pipeline` - SQL-based pipelining

use super::{
    PgConnection, PgError, PgResult, is_ignorable_session_message, is_ignorable_session_msg_type,
    unexpected_backend_message, unexpected_backend_msg_type,
};
use crate::protocol::{AstEncoder, BackendMessage, PgEncoder};
use bytes::{Bytes, BytesMut};

/// Strategy for AST pipeline execution.
///
/// `Auto` favors the cached prepared-statement path for large batches and
/// one-shot execution for tiny batches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AstPipelineMode {
    /// Heuristic strategy:
    /// - small batch => `OneShot`
    /// - larger batch => `Cached`
    #[default]
    Auto,
    /// Parse+Bind+Execute for each command in the batch.
    OneShot,
    /// Cache prepared SQL templates and execute Bind+Execute in hot path.
    Cached,
}

impl AstPipelineMode {
    const AUTO_CACHE_MIN_BATCH: usize = 8;

    #[inline]
    fn resolve_for_batch_len(self, batch_len: usize) -> Self {
        match self {
            Self::Auto => {
                if batch_len >= Self::AUTO_CACHE_MIN_BATCH {
                    Self::Cached
                } else {
                    Self::OneShot
                }
            }
            mode => mode,
        }
    }
}

#[inline]
fn return_with_desync<T>(conn: &mut PgConnection, err: PgError) -> PgResult<T> {
    if matches!(
        err,
        PgError::Protocol(_) | PgError::Connection(_) | PgError::Timeout(_)
    ) {
        conn.mark_io_desynced();
    }
    Err(err)
}

#[inline]
fn return_callback_error_with_desync<T>(conn: &mut PgConnection, err: PgError) -> PgResult<T> {
    conn.mark_io_desynced();
    Err(err)
}

#[inline]
fn capture_query_server_error(conn: &mut PgConnection, slot: &mut Option<PgError>, err: PgError) {
    if slot.is_some() {
        return;
    }
    if err.is_prepared_statement_retryable() {
        conn.clear_prepared_statement_state();
    }
    *slot = Some(err);
}

#[inline]
fn rollback_new_cached_statements_from(
    conn: &mut PgConnection,
    new_stmt_hashes: &[u64],
    start_idx: usize,
) {
    for sql_hash in &new_stmt_hashes[start_idx.min(new_stmt_hashes.len())..] {
        conn.stmt_cache.remove(sql_hash);
        let stmt_name = super::prepared::stmt_name_from_hash(*sql_hash);
        conn.prepared_statements.remove(&stmt_name);
        conn.column_info_cache.remove(sql_hash);
    }
}

#[inline]
fn rollback_new_cached_statements(conn: &mut PgConnection, new_stmt_hashes: &[u64]) {
    rollback_new_cached_statements_from(conn, new_stmt_hashes, 0);
}

#[inline]
fn enforce_prepared_statement_cache_limit(conn: &mut PgConnection) {
    while conn.prepared_statements.len() > PgConnection::MAX_PREPARED_PER_CONN {
        conn.evict_prepared_if_full();
    }
}

#[inline]
fn reconcile_new_cached_statements_after_server_error(
    conn: &mut PgConnection,
    new_stmt_hashes: &[u64],
    parses: &[Option<u64>],
    parse_completes: usize,
    err: &PgError,
) {
    // Unnamed Parses complete too; count only registered ones.
    let registered_parsed = parses[..parse_completes.min(parses.len())]
        .iter()
        .filter(|parse| parse.is_some())
        .count();
    if err.is_prepared_statement_already_exists() {
        // The server holds a name this batch tried to register, with SQL
        // this connection did not record: close it so a retry parses afresh.
        for sql_hash in &new_stmt_hashes[registered_parsed.min(new_stmt_hashes.len())..] {
            conn.pending_statement_closes
                .push(super::prepared::stmt_name_from_hash(*sql_hash));
        }
    }
    rollback_new_cached_statements_from(conn, new_stmt_hashes, registered_parsed);
    enforce_prepared_statement_cache_limit(conn);
}

#[inline]
fn reserve_prepared_pipeline_write_buf(
    conn: &mut PgConnection,
    stmt: &super::PreparedStatement,
    params_batch: &[Vec<Option<Vec<u8>>>],
    result_format: i16,
) -> PgResult<()> {
    conn.write_buf.clear();
    let mut needed = 5usize;
    for params in params_batch {
        let bind_execute = PgEncoder::bind_execute_wire_len_with_formats(
            &stmt.name,
            params,
            PgEncoder::FORMAT_TEXT,
            result_format,
        )
        .map_err(|e| PgError::Encode(e.to_string()))?;
        needed = needed
            .checked_add(bind_execute)
            .ok_or_else(|| PgError::Encode("prepared pipeline batch too large".to_string()))?;
    }
    conn.write_buf.reserve(needed);
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct FastExtendedFlowConfig {
    expected_queries: usize,
    allow_parse_complete: bool,
    require_parse_before_bind: bool,
    no_data_counts_as_completion: bool,
    allow_no_data_nonterminal: bool,
    expected_parse_completes: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct FastExtendedFlowTracker {
    cfg: FastExtendedFlowConfig,
    completed_queries: usize,
    parse_completes: usize,
    current_parse_seen: bool,
    current_bind_seen: bool,
}

impl FastExtendedFlowTracker {
    fn new(cfg: FastExtendedFlowConfig) -> Self {
        Self {
            cfg,
            completed_queries: 0,
            parse_completes: 0,
            current_parse_seen: false,
            current_bind_seen: false,
        }
    }

    fn completed_queries(&self) -> usize {
        self.completed_queries
    }

    fn validate_msg_type(
        &mut self,
        msg_type: u8,
        context: &'static str,
        error_pending: bool,
