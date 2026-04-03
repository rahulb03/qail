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
            )));
        }
    }
    if !chars.all(|c| c == '_' || c.is_ascii_alphanumeric()) {
        return Err(PgError::Query(format!(
            "{} '{}' contains unsupported characters (allowed: [A-Za-z0-9_])",
            kind, ident
        )));
    }
    Ok(())
}

fn sql_single_quote_literal(value: &str) -> PgResult<String> {
    if value.contains('\0') {
        return Err(PgError::Query(
            "replication option value contains NUL byte".to_string(),
        ));
    }
    Ok(value.replace('\'', "''"))
}

fn parse_lsn_text(lsn: &str) -> PgResult<u64> {
    let mut parts = lsn.split('/');
    let high = parts
        .next()
        .ok_or_else(|| PgError::Query(format!("Invalid LSN '{}'", lsn)))?;
    let low = parts
        .next()
        .ok_or_else(|| PgError::Query(format!("Invalid LSN '{}'", lsn)))?;
    if parts.next().is_some() {
        return Err(PgError::Query(format!("Invalid LSN '{}'", lsn)));
    }
    let high = u32::from_str_radix(high, 16)
        .map_err(|_| PgError::Query(format!("Invalid LSN '{}'", lsn)))?;
    let low = u32::from_str_radix(low, 16)
        .map_err(|_| PgError::Query(format!("Invalid LSN '{}'", lsn)))?;
    Ok(((high as u64) << 32) | (low as u64))
}

#[cfg(test)]
fn format_lsn(lsn: u64) -> String {
    format!("{:X}/{:08X}", (lsn >> 32) as u32, lsn as u32)
}

fn required_text(row: &PgRow, idx: usize, field: &str) -> PgResult<String> {
    row.get_string(idx).ok_or_else(|| {
        PgError::Protocol(format!("Missing or invalid '{}' in replication row", field))
    })
}

fn parse_identify_system_row(row: &PgRow) -> PgResult<IdentifySystem> {
    let system_id = required_text(row, 0, "systemid")?;
    let timeline = required_text(row, 1, "timeline")?
        .parse::<u32>()
        .map_err(|e| PgError::Protocol(format!("Invalid timeline value: {}", e)))?;
    let xlog_pos = required_text(row, 2, "xlogpos")?;
    let dbname = row.get_string(3).filter(|v| !v.is_empty());

    Ok(IdentifySystem {
        system_id,
        timeline,
        xlog_pos,
        dbname,
    })
}

fn parse_create_slot_row(row: &PgRow) -> PgResult<ReplicationSlotInfo> {
    let slot_name = required_text(row, 0, "slot_name")?;
    let consistent_point = required_text(row, 1, "consistent_point")?;
    let snapshot_name = row.get_string(2).filter(|v| !v.is_empty());
    let output_plugin = required_text(row, 3, "output_plugin")?;

    Ok(ReplicationSlotInfo {
        slot_name,
        consistent_point,
        snapshot_name,
        output_plugin,
    })
}

fn build_create_logical_replication_slot_sql(
    slot_name: &str,
    output_plugin: &str,
    temporary: bool,
    two_phase: bool,
) -> PgResult<String> {
    validate_ident("slot_name", slot_name)?;
    validate_ident("output_plugin", output_plugin)?;

    let mut sql = String::from("CREATE_REPLICATION_SLOT ");
    sql.push_str(slot_name);
    if temporary {
        sql.push_str(" TEMPORARY");
    }
    sql.push_str(" LOGICAL ");
    sql.push_str(output_plugin);
    if two_phase {
        sql.push_str(" TWO_PHASE");
    }
    Ok(sql)
}

fn build_drop_replication_slot_sql(slot_name: &str, wait: bool) -> PgResult<String> {
    validate_ident("slot_name", slot_name)?;
    let mut sql = String::from("DROP_REPLICATION_SLOT ");
    sql.push_str(slot_name);
    if wait {
        sql.push_str(" WAIT");
    }
    Ok(sql)
}

fn build_start_logical_replication_sql(
    slot_name: &str,
    start_lsn: &str,
    options: &[ReplicationOption],
) -> PgResult<String> {
    validate_ident("slot_name", slot_name)?;
    let _ = parse_lsn_text(start_lsn)?;
    if options.len() > MAX_REPLICATION_OPTIONS {
        return Err(PgError::Query(format!(
            "too many replication options: {} (max {})",
            options.len(),
            MAX_REPLICATION_OPTIONS
        )));
    }

    let mut sql = format!("START_REPLICATION SLOT {} LOGICAL {}", slot_name, start_lsn);
    if !options.is_empty() {
        sql.push_str(" (");
        for (idx, opt) in options.iter().enumerate() {
            validate_ident("replication option key", &opt.key)?;
            if opt.value.len() > MAX_REPLICATION_OPTION_VALUE_BYTES {
                return Err(PgError::Query(format!(
                    "replication option '{}' value too large: {} bytes (max {})",
                    opt.key,
                    opt.value.len(),
                    MAX_REPLICATION_OPTION_VALUE_BYTES
                )));
            }
            if idx > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&opt.key);
            sql.push_str(" '");
            sql.push_str(&sql_single_quote_literal(&opt.value)?);
            sql.push('\'');
        }
        sql.push(')');
    }
    Ok(sql)
}

fn parse_copy_data_message(payload: &[u8]) -> PgResult<ReplicationStreamMessage> {
    if payload.is_empty() {
        return Err(PgError::Protocol(
            "Replication CopyData payload is empty".to_string(),
        ));
    }
    match payload[0] {
        b'w' => {
            if payload.len() < 25 {
                return Err(PgError::Protocol(format!(
                    "XLogData payload too short: {} bytes",
                    payload.len()
                )));
            }
            let wal_start = u64::from_be_bytes(
                payload[1..9]
                    .try_into()
                    .map_err(|_| PgError::Protocol("Invalid wal_start bytes".to_string()))?,
            );
            let wal_end = u64::from_be_bytes(
                payload[9..17]
                    .try_into()
                    .map_err(|_| PgError::Protocol("Invalid wal_end bytes".to_string()))?,
            );
            let server_time_micros = i64::from_be_bytes(
                payload[17..25]
                    .try_into()
                    .map_err(|_| PgError::Protocol("Invalid server time bytes".to_string()))?,
            );
            if wal_end < wal_start {
                return Err(PgError::Protocol(format!(
                    "XLogData wal_end {} is behind wal_start {}",
                    wal_end, wal_start
                )));
            }
            let data_len = payload.len() - 25;
            if data_len > MAX_REPLICATION_XLOGDATA_BYTES {
                return Err(PgError::Protocol(format!(
                    "XLogData payload too large: {} bytes (max {})",
                    data_len, MAX_REPLICATION_XLOGDATA_BYTES
                )));
            }
            Ok(ReplicationStreamMessage::XLogData(ReplicationXLogData {
                wal_start,
                wal_end,
                server_time_micros,
                data: payload[25..].to_vec(),
            }))
        }
        b'k' => {
            if payload.len() != 18 {
                return Err(PgError::Protocol(format!(
                    "Keepalive payload must be 18 bytes, got {}",
                    payload.len()
                )));
            }
            let wal_end =
                u64::from_be_bytes(payload[1..9].try_into().map_err(|_| {
                    PgError::Protocol("Invalid keepalive wal_end bytes".to_string())
                })?);
            let server_time_micros = i64::from_be_bytes(
                payload[9..17]
                    .try_into()
                    .map_err(|_| PgError::Protocol("Invalid keepalive time bytes".to_string()))?,
            );
            let reply_requested = match payload[17] {
                0 => false,
                1 => true,
                other => {
                    return Err(PgError::Protocol(format!(
                        "Keepalive reply_requested must be 0 or 1, got {}",
                        other
                    )));
                }
            };
            Ok(ReplicationStreamMessage::Keepalive(ReplicationKeepalive {
                wal_end,
                server_time_micros,
                reply_requested,
            }))
        }
