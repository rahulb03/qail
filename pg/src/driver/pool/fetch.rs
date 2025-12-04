//! Fetch methods for PooledConnection: uncached, fast, cached, typed, and pipelined-RLS variants.

use super::connection::PooledConnection;
use super::lifecycle::MAX_HOT_STATEMENTS;
use crate::driver::connection::{RecordedName, StatementSlot};
use crate::driver::{
    PgConnection, PgError, PgResult, ResultFormat,
    extended_flow::{ExtendedFlowConfig, ExtendedFlowTracker},
    is_ignorable_session_message, unexpected_backend_message,
};
use std::sync::Arc;

#[inline]
fn rollback_cache_miss_statement_registration(
    conn: &mut PgConnection,
    registered: bool,
    sql_hash: u64,
    stmt_name: &str,
) {
    if registered {
        conn.stmt_cache.remove(&sql_hash);
        conn.prepared_statements.remove(stmt_name);
        conn.column_info_cache.remove(&sql_hash);
    }
}

/// Roll back a registered Parse that did not complete. On 42P05 the server
/// holds the name with SQL this connection did not record, so it is also
/// closed before the retry parses again.
#[inline]
fn release_failed_cache_miss_registration(
    conn: &mut PgConnection,
    registers: bool,
    sql_hash: u64,
    stmt_name: &str,
    err: &PgError,
) {
    if registers && err.is_prepared_statement_already_exists() {
        conn.release_unrecorded_statement(Some(sql_hash), stmt_name);
    } else {
        rollback_cache_miss_statement_registration(conn, registers, sql_hash, stmt_name);
    }
}

/// Buffer Parse + Describe(Statement) for `slot` into `write_buf` and return
/// the statement name to Bind. A named Parse is registered here.
fn write_cached_statement_parse(
    conn: &mut PgConnection,
    slot: StatementSlot,
    sql_hash: u64,
) -> PgResult<String> {
    use crate::protocol::PgEncoder;

    let name = match slot {
        StatementSlot::Reuse(name) => return Ok(name),
        StatementSlot::Parse(name) => {
            conn.evict_prepared_if_full();
            name
        }
        StatementSlot::Unnamed => String::new(),
    };
    let sql_str = encoded_sql_str(&conn.sql_buf)?;
    let parse_msg = PgEncoder::try_encode_parse(&name, sql_str, &[])?;
    let describe_msg = PgEncoder::try_encode_describe(false, &name)?;
    conn.write_buf.extend_from_slice(&parse_msg);
    conn.write_buf.extend_from_slice(&describe_msg);
    if !name.is_empty() {
        let sql = sql_str.to_string();
        conn.stmt_cache.put(sql_hash, name.clone());
        conn.prepared_statements.insert(name.clone(), sql);
    }
    Ok(name)
}

#[inline]
fn register_hot_statement_after_parse_success(
    pool: &super::lifecycle::PgPoolInner,
    sql_hash: u64,
    stmt_name: &str,
    sql: &str,
) {
    if let Ok(mut hot) = pool.hot_statements.write()
        && (hot.contains_key(&sql_hash) || hot.len() < MAX_HOT_STATEMENTS)
    {
        hot.insert(sql_hash, (stmt_name.to_string(), sql.to_string()));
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
fn encoded_sql_str(sql_buf: &[u8]) -> PgResult<&str> {
    std::str::from_utf8(sql_buf)
        .map_err(|e| PgError::Encode(format!("encoded SQL is not UTF-8: {}", e)))
}

async fn drain_extended_responses_after_rls_setup_error(conn: &mut PgConnection) -> PgResult<()> {
    loop {
        let msg = conn.recv().await?;
        match msg {
            crate::protocol::BackendMessage::ReadyForQuery(_) => return Ok(()),
            crate::protocol::BackendMessage::ErrorResponse(_) => {}
            msg if is_ignorable_session_message(&msg) => {}
            // Best-effort drain: consume everything until Sync's ReadyForQuery.
            _ => {}
