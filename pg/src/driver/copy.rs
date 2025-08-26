//! COPY protocol methods for PostgreSQL bulk operations.
//!

use super::{
    PgConnection, PgError, PgResult, is_ignorable_session_message, parse_affected_rows,
    unexpected_backend_message,
};
use crate::protocol::{AstEncoder, BackendMessage, PgEncoder};
use bytes::BytesMut;
use qail_core::ast::{Action, Qail};
use std::future::Future;

/// Quote a single SQL identifier atom for COPY statements.
pub(crate) fn quote_copy_column_ident(ident: &str) -> PgResult<String> {
    if ident.is_empty() {
        return Err(PgError::Query(
            "COPY column identifier is empty".to_string(),
        ));
    }
    if ident.contains('\0') {
        return Err(PgError::Query(
            "COPY column identifier contains NUL byte".to_string(),
        ));
    }
    Ok(format!("\"{}\"", ident.replace('"', "\"\"")))
}

/// Quote a COPY table reference, preserving schema-qualified names.
pub(crate) fn quote_copy_table_ref(table: &str) -> PgResult<String> {
    if table.is_empty() {
        return Err(PgError::Query("COPY table identifier is empty".to_string()));
    }
    if table.contains('\0') {
        return Err(PgError::Query(
            "COPY table identifier contains NUL byte".to_string(),
        ));
    }

    table
        .split('.')
        .map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return Err(PgError::Query(
                    "COPY table identifier contains an empty path segment".to_string(),
                ));
            }
            quote_copy_column_ident(part)
        })
        .collect::<PgResult<Vec<_>>>()
        .map(|parts| parts.join("."))
}

fn parse_copy_text_row(line: &[u8]) -> PgResult<Vec<String>> {
    let line = if line.ends_with(b"\r") {
        &line[..line.len().saturating_sub(1)]
    } else {
        line
    };

    let mut fields = Vec::new();
    let mut start = 0;
    for (idx, byte) in line.iter().enumerate() {
        if *byte == b'\t' {
            fields.push(decode_copy_text_field(&line[start..idx])?);
            start = idx + 1;
        }
    }
    fields.push(decode_copy_text_field(&line[start..])?);
    Ok(fields)
}

fn decode_copy_text_field(field: &[u8]) -> PgResult<String> {
    if field == b"\\N" {
        return Err(PgError::Protocol(
            "COPY text NULL cannot be represented by Vec<String>; use copy_export_stream_raw for nullable exports"
                .to_string(),
        ));
    }

    let mut out = Vec::with_capacity(field.len());
    let mut idx = 0;
    while idx < field.len() {
        if field[idx] != b'\\' {
            out.push(field[idx]);
            idx += 1;
            continue;
        }

        let Some(&escaped) = field.get(idx + 1) else {
            return Err(PgError::Protocol(
                "COPY text field ends with incomplete backslash escape".to_string(),
            ));
        };

        match escaped {
            b'b' => {
                out.push(0x08);
                idx += 2;
            }
            b'f' => {
                out.push(0x0c);
                idx += 2;
            }
            b'n' => {
                out.push(b'\n');
                idx += 2;
            }
            b'r' => {
                out.push(b'\r');
                idx += 2;
            }
            b't' => {
                out.push(b'\t');
                idx += 2;
