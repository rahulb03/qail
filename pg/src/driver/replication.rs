//! Replication helpers.
//!
//! Current scope:
//! - `IDENTIFY_SYSTEM`
//! - `CREATE_REPLICATION_SLOT ... LOGICAL ...`
//! - `DROP_REPLICATION_SLOT`
//! - `START_REPLICATION SLOT ... LOGICAL ...`
//! - CopyBoth stream message decode (`XLogData`, keepalive)
//! - Standby status updates (`'r'`)

use super::{
    PgConnection, PgDriver, PgError, PgResult, PgRow, is_ignorable_session_message,
    unexpected_backend_message,
};
use crate::protocol::{BackendMessage, PgEncoder};

/// Output of `IDENTIFY_SYSTEM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentifySystem {
    /// Cluster system identifier.
    pub system_id: String,
    /// Current timeline ID.
    pub timeline: u32,
    /// Current WAL/LSN position as text (e.g. `0/16B6C50`).
    pub xlog_pos: String,
    /// Database name for logical replication sessions (if provided by server).
    pub dbname: Option<String>,
}

/// Output of `CREATE_REPLICATION_SLOT ... LOGICAL ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationSlotInfo {
    /// Created slot name.
    pub slot_name: String,
    /// Consistent point at which the slot became valid.
    pub consistent_point: String,
    /// Exported snapshot name (if any).
    pub snapshot_name: Option<String>,
    /// Output plugin used by this logical slot.
    pub output_plugin: String,
}

/// Metadata returned when a logical replication stream starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationStreamStart {
    /// Copy format (0=text, 1=binary).
    pub format: u8,
    /// Per-column format codes.
    pub column_formats: Vec<u8>,
}

/// WAL payload message from `CopyData('w' ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationXLogData {
    /// WAL start position of this payload.
    pub wal_start: u64,
    /// Current WAL end on server.
    pub wal_end: u64,
    /// Server clock in microseconds since PostgreSQL epoch (2000-01-01).
    pub server_time_micros: i64,
    /// Output-plugin payload bytes.
    pub data: Vec<u8>,
}

/// Keepalive message from `CopyData('k' ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationKeepalive {
    /// Current WAL end on server.
    pub wal_end: u64,
    /// Server clock in microseconds since PostgreSQL epoch (2000-01-01).
    pub server_time_micros: i64,
    /// Whether server requests an immediate status reply.
    pub reply_requested: bool,
}

/// Logical replication stream message decoded from `CopyData`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplicationStreamMessage {
    /// XLog data frame (`'w'`).
    XLogData(ReplicationXLogData),
    /// Primary keepalive frame (`'k'`).
    Keepalive(ReplicationKeepalive),
    /// Unknown CopyData sub-message tag.
    Raw { tag: u8, payload: Vec<u8> },
}

/// Plugin options used in `START_REPLICATION ... LOGICAL ... (k 'v', ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicationOption {
    /// Option key (strict identifier).
    pub key: String,
    /// Option value (quoted SQL string in command text).
    pub value: String,
}

const MAX_REPLICATION_OPTIONS: usize = 64;
const MAX_REPLICATION_OPTION_VALUE_BYTES: usize = 16 * 1024;
const MAX_REPLICATION_XLOGDATA_BYTES: usize = 16 * 1024 * 1024;

fn validate_ident(kind: &str, ident: &str) -> PgResult<()> {
    if ident.is_empty() {
        return Err(PgError::Query(format!("{} must not be empty", kind)));
    }
    if ident.len() > 63 {
        return Err(PgError::Query(format!(
            "{} '{}' exceeds PostgreSQL identifier limit (63 bytes)",
            kind, ident
        )));
    }
    let mut chars = ident.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => {
            return Err(PgError::Query(format!(
                "{} '{}' must start with [A-Za-z_]",
                kind, ident
