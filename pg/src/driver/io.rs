//! Core I/O operations for PostgreSQL connection.
//!
//! This module provides low-level send/receive methods.

use super::{PgBytesRow, PgConnection, PgError, PgResult, is_ignorable_session_message};
use crate::protocol::{BackendMessage, FrontendMessage, PgEncoder};
use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(crate) const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024; // 64 MB — prevents OOM from malicious server messages

/// Maximum undrained LISTEN/NOTIFY notifications buffered per connection.
/// `MAX_MESSAGE_SIZE` caps a single frame; this caps the aggregate queue so a
/// server streaming unsolicited NotificationResponse frames while the client
/// is blocked in a receive loop cannot grow memory without bound.
pub(crate) const MAX_BUFFERED_NOTIFICATIONS: usize = 8192;

/// Maximum channel + payload bytes for a single buffered notification.
/// A real PostgreSQL server caps NOTIFY payloads at ~8000 bytes and channel
/// names at 63; a larger frame is a hostile peer inflating the queue, so the
/// aggregate buffered memory stays bounded by
/// `MAX_BUFFERED_NOTIFICATIONS * MAX_NOTIFICATION_BYTES`.
pub(crate) const MAX_NOTIFICATION_BYTES: usize = 16 * 1024;

/// Default read timeout for individual socket reads.
/// Prevents Slowloris DoS where a server sends partial data then goes silent.
const DEFAULT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Default write timeout for individual socket writes/flushes.
/// Prevents indefinitely blocked writes from pinning pool slots.
const DEFAULT_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const READ_SPARE_LOW_WATERMARK: usize = 64 * 1024;

#[inline]
fn reserve_read_spare_capacity(buffer: &mut BytesMut) {
    let spare = buffer.capacity().saturating_sub(buffer.len());
    if spare < READ_SPARE_LOW_WATERMARK {
        let target_spare = READ_SPARE_LOW_WATERMARK.max(buffer.capacity());
        buffer.reserve(target_spare.saturating_sub(spare));
    }
}

#[inline]
fn parse_data_row_payload_owned(payload: &[u8]) -> PgResult<Vec<Option<Vec<u8>>>> {
    if payload.len() < 2 {
        return Err(PgError::Protocol("DataRow payload too short".into()));
    }

    let raw_count = i16::from_be_bytes([payload[0], payload[1]]);
    if raw_count < 0 {
        return Err(PgError::Protocol(format!(
            "DataRow invalid column count: {}",
            raw_count
        )));
    }
    let column_count = raw_count as usize;
    if column_count > (payload.len() - 2) / 4 + 1 {
        return Err(PgError::Protocol(format!(
            "DataRow claims {} columns but payload is only {} bytes",
            column_count,
            payload.len()
        )));
    }

    let mut columns = Vec::with_capacity(column_count);
    let mut pos = 2;
    for _ in 0..column_count {
        if pos + 4 > payload.len() {
            return Err(PgError::Protocol(
                "DataRow truncated: missing column length".into(),
            ));
        }

        let len = i32::from_be_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]);
        pos += 4;

        if len == -1 {
            columns.push(None);
            continue;
        }
        if len < -1 {
            return Err(PgError::Protocol(format!(
                "DataRow invalid column length: {}",
                len
            )));
        }

        let len = len as usize;
        if len > payload.len().saturating_sub(pos) {
            return Err(PgError::Protocol(
                "DataRow truncated: column data exceeds payload".into(),
            ));
        }
        columns.push(Some(payload[pos..pos + len].to_vec()));
        pos += len;
    }

    if pos != payload.len() {
        return Err(PgError::Protocol("DataRow has trailing bytes".into()));
    }

    Ok(columns)
}

#[inline]
fn parse_data_row_payload_reuse(
    payload: &[u8],
    columns: &mut Vec<Option<Vec<u8>>>,
) -> PgResult<()> {
    if payload.len() < 2 {
        return Err(PgError::Protocol("DataRow payload too short".into()));
    }

    let raw_count = i16::from_be_bytes([payload[0], payload[1]]);
    if raw_count < 0 {
        return Err(PgError::Protocol(format!(
            "DataRow invalid column count: {}",
            raw_count
        )));
    }
    let column_count = raw_count as usize;
    if column_count > (payload.len() - 2) / 4 + 1 {
        return Err(PgError::Protocol(format!(
            "DataRow claims {} columns but payload is only {} bytes",
            column_count,
            payload.len()
        )));
    }

    let previous_len = columns.len();
    if previous_len < column_count {
        columns.reserve(column_count - previous_len);
    }

    let mut pos = 2usize;
    for idx in 0..column_count {
        if pos + 4 > payload.len() {
            return Err(PgError::Protocol(
                "DataRow truncated: missing column length".into(),
            ));
        }

        let len = i32::from_be_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]);
        pos += 4;

        if len == -1 {
            if idx < previous_len {
                columns[idx] = None;
            } else {
                columns.push(None);
            }
            continue;
        }
        if len < -1 {
            return Err(PgError::Protocol(format!(
                "DataRow invalid column length: {}",
                len
            )));
        }

        let len = len as usize;
        if len > payload.len().saturating_sub(pos) {
            return Err(PgError::Protocol(
                "DataRow truncated: column data exceeds payload".into(),
            ));
        }
        let value = &payload[pos..pos + len];
        pos += len;

        if idx < previous_len {
            match &mut columns[idx] {
                Some(buf) => {
                    buf.clear();
                    buf.extend_from_slice(value);
                }
                None => columns[idx] = Some(value.to_vec()),
            }
        } else {
            columns.push(Some(value.to_vec()));
        }
    }

    if columns.len() > column_count {
        columns.truncate(column_count);
    }

    if pos != payload.len() {
        return Err(PgError::Protocol("DataRow has trailing bytes".into()));
    }

    Ok(())
}

#[inline]
fn parse_data_row_payload_zerocopy(payload: Bytes, row: &mut PgBytesRow) -> PgResult<()> {
    if payload.len() < 2 {
        return Err(PgError::Protocol("DataRow payload too short".into()));
    }

    let raw_count = i16::from_be_bytes([payload[0], payload[1]]);
    if raw_count < 0 {
        return Err(PgError::Protocol(format!(
            "DataRow invalid column count: {}",
            raw_count
        )));
    }
    let column_count = raw_count as usize;
    if column_count > (payload.len() - 2) / 4 + 1 {
        return Err(PgError::Protocol(format!(
            "DataRow claims {} columns but payload is only {} bytes",
            column_count,
            payload.len()
        )));
    }

    row.payload = payload;
    row.spans.clear();
    if row.spans.capacity() < column_count {
        row.spans.reserve(column_count - row.spans.capacity());
    }

    let mut pos = 2usize;
    for _ in 0..column_count {
        if pos + 4 > row.payload.len() {
            return Err(PgError::Protocol(
                "DataRow truncated: missing column length".into(),
            ));
        }

        let len = i32::from_be_bytes([
            row.payload[pos],
            row.payload[pos + 1],
            row.payload[pos + 2],
            row.payload[pos + 3],
        ]);
        pos += 4;

        if len == -1 {
            row.spans.push(None);
            continue;
        }
        if len < -1 {
            return Err(PgError::Protocol(format!(
                "DataRow invalid column length: {}",
                len
            )));
        }

        let len = len as usize;
        if len > row.payload.len().saturating_sub(pos) {
            return Err(PgError::Protocol(
                "DataRow truncated: column data exceeds payload".into(),
            ));
        }
        row.spans.push(Some((pos, len)));
        pos += len;
    }

    if pos != row.payload.len() {
        return Err(PgError::Protocol("DataRow has trailing bytes".into()));
    }

    Ok(())
}

#[inline]
fn parse_first_column_payload_zerocopy(payload: Bytes) -> PgResult<Option<Bytes>> {
    if payload.len() < 2 {
        return Err(PgError::Protocol("DataRow payload too short".into()));
    }

    let raw_count = i16::from_be_bytes([payload[0], payload[1]]);
    if raw_count < 0 {
        return Err(PgError::Protocol(format!(
            "DataRow invalid column count: {}",
            raw_count
        )));
    }
    let column_count = raw_count as usize;
    if column_count > (payload.len() - 2) / 4 + 1 {
        return Err(PgError::Protocol(format!(
            "DataRow claims {} columns but payload is only {} bytes",
            column_count,
            payload.len()
        )));
    }

    let mut pos = 2usize;
    let mut first_column = None;

    for idx in 0..column_count {
        if pos + 4 > payload.len() {
            return Err(PgError::Protocol(
                "DataRow truncated: missing column length".into(),
            ));
        }

        let len = i32::from_be_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]);
        pos += 4;

        if len == -1 {
            if idx == 0 {
                first_column = None;
            }
            continue;
        }
        if len < -1 {
            return Err(PgError::Protocol(format!(
                "DataRow invalid column length: {}",
                len
            )));
        }

        let len = len as usize;
        if len > payload.len().saturating_sub(pos) {
            return Err(PgError::Protocol(
                "DataRow truncated: column data exceeds payload".into(),
            ));
        }

        if idx == 0 {
            first_column = Some(payload.slice(pos..pos + len));
        }
        pos += len;
    }

    if pos != payload.len() {
        return Err(PgError::Protocol("DataRow has trailing bytes".into()));
    }

    Ok(first_column)
}

