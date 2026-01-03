//! Query execution methods for PostgreSQL connection.
//!
//! This module provides query, query_cached, and execute_simple.

use super::{
    PgConnection, PgError, PgResult,
    extended_flow::{ExtendedFlowConfig, ExtendedFlowTracker},
    is_ignorable_session_message, is_ignorable_session_msg_type, unexpected_backend_message,
    unexpected_backend_msg_type,
};
use crate::protocol::{BackendMessage, PgEncoder};
use bytes::{Bytes, BytesMut};
use std::time::{Duration, Instant};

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
fn prepared_bind_execute_sync_wire_len(
    statement: &str,
    params: &[Option<Vec<u8>>],
    result_format: i16,
) -> PgResult<usize> {
    let needed = PgEncoder::bind_execute_sync_wire_len_with_formats(
        statement,
        params,
        PgEncoder::FORMAT_TEXT,
        result_format,
    )
    .map_err(|e| PgError::Encode(e.to_string()))?;
    Ok(needed)
}

#[inline]
fn validate_prepared_single_handle(
    conn: &PgConnection,
    stmt: &super::PreparedStatement,
) -> PgResult<()> {
    if conn.records_prepared_statement(stmt) {
        Ok(())
    } else {
        Err(PgError::Query(
            "Statement not prepared. Call prepare() first.".to_string(),
        ))
    }
}

#[inline]
fn reserve_prepared_single_write_buf(
    conn: &mut PgConnection,
    stmt: &super::PreparedStatement,
    params: &[Option<Vec<u8>>],
    result_format: i16,
) -> PgResult<()> {
    validate_prepared_single_handle(conn, stmt)?;
    conn.write_buf.clear();
    let needed = prepared_bind_execute_sync_wire_len(&stmt.name, params, result_format)?;
    conn.write_buf.reserve(needed);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SimpleStatementState {
    AwaitingResult,
    InRowStream,
}

#[derive(Debug, Clone, Copy)]
struct SimpleFlowTracker {
    state: SimpleStatementState,
    saw_completion: bool,
}

impl SimpleFlowTracker {
    fn new() -> Self {
        Self {
            state: SimpleStatementState::AwaitingResult,
            saw_completion: false,
        }
    }

    fn on_row_description(&mut self, context: &'static str) -> PgResult<()> {
        if self.state == SimpleStatementState::InRowStream {
            return Err(PgError::Protocol(format!(
                "{}: duplicate RowDescription before statement completion",
                context
            )));
        }
        self.state = SimpleStatementState::InRowStream;
        self.saw_completion = false;
        Ok(())
    }

    fn on_data_row(&self, context: &'static str) -> PgResult<()> {
        if self.state != SimpleStatementState::InRowStream {
            return Err(PgError::Protocol(format!(
                "{}: DataRow before RowDescription",
                context
            )));
        }
        Ok(())
    }

    fn on_command_complete(&mut self) {
        self.state = SimpleStatementState::AwaitingResult;
        self.saw_completion = true;
    }

    fn on_empty_query_response(&mut self, context: &'static str) -> PgResult<()> {
        if self.state == SimpleStatementState::InRowStream {
            return Err(PgError::Protocol(format!(
                "{}: EmptyQueryResponse during active row stream",
                context
            )));
        }
        self.saw_completion = true;
        Ok(())
    }

    fn on_ready_for_query(&self, context: &'static str, error_pending: bool) -> PgResult<()> {
        if error_pending {
            return Ok(());
        }
        if self.state == SimpleStatementState::InRowStream {
            return Err(PgError::Protocol(format!(
                "{}: ReadyForQuery before CommandComplete",
                context
            )));
        }
        if !self.saw_completion {
            return Err(PgError::Protocol(format!(
                "{}: ReadyForQuery before completion",
                context
            )));
        }
        Ok(())
    }
}

impl PgConnection {
    fn validate_param_type_arity(params: &[Option<Vec<u8>>], param_types: &[u32]) -> PgResult<()> {
        if !param_types.is_empty() && param_types.len() != params.len() {
            return Err(PgError::Encode(format!(
                "parameter type count {} does not match parameter count {}",
                param_types.len(),
                params.len()
            )));
        }
        Ok(())
    }

