//! Connection unit tests.

use super::helpers::{md5_password_message, parse_affected_rows, select_scram_mechanism};
use crate::driver::{PgError, ScramChannelBindingMode};
#[cfg(unix)]
use {
    super::types::{PgConnection, StatementCache},
    crate::driver::ColumnInfo,
    crate::driver::stream::PgStream,
    bytes::BytesMut,
    std::collections::{HashMap, VecDeque},
    std::num::NonZeroUsize,
    std::sync::Arc,
    tokio::net::UnixStream,
};

#[cfg(unix)]
fn test_conn() -> PgConnection {
    let (unix_stream, _peer) = UnixStream::pair().expect("unix stream pair");
    PgConnection {
        stream: PgStream::Unix(unix_stream),
        buffer: BytesMut::with_capacity(1024),
        write_buf: BytesMut::with_capacity(1024),
        sql_buf: BytesMut::with_capacity(256),
        params_buf: Vec::new(),
        prepared_statements: HashMap::new(),
        stmt_cache: StatementCache::new(NonZeroUsize::new(2).expect("non-zero")),
        column_info_cache: HashMap::new(),
        process_id: 0,
        cancel_key_bytes: Vec::new(),
        requested_protocol_minor: PgConnection::default_protocol_minor(),
        negotiated_protocol_minor: PgConnection::default_protocol_minor(),
        notifications: VecDeque::new(),
        replication_stream_active: false,
        replication_mode_enabled: false,
        last_replication_wal_end: None,
        io_desynced: false,
        pending_statement_closes: Vec::new(),
        draining_statement_closes: false,
    }
}

#[test]
fn test_md5_password_message_known_vector() {
    let hash = md5_password_message("postgres", "secret", [0x12, 0x34, 0x56, 0x78]);
    assert_eq!(hash, "md521561af64619ca746c2a6c4d6cbedb30");
}

#[test]
fn test_md5_password_message_is_stable() {
    let a = md5_password_message("user_a", "pw", [1, 2, 3, 4]);
    let b = md5_password_message("user_a", "pw", [1, 2, 3, 4]);
    assert_eq!(a, b);
    assert!(a.starts_with("md5"));
    assert_eq!(a.len(), 35);
}

#[test]
fn test_select_scram_plus_when_binding_available() {
    let mechanisms = vec![
        "SCRAM-SHA-256".to_string(),
        "SCRAM-SHA-256-PLUS".to_string(),
    ];
    let binding = vec![1, 2, 3];
    let (mechanism, selected_binding) = select_scram_mechanism(
        &mechanisms,
        Some(binding.clone()),
        ScramChannelBindingMode::Prefer,
    )
    .unwrap();
    assert_eq!(mechanism, "SCRAM-SHA-256-PLUS");
    assert_eq!(selected_binding, Some(binding));
}

#[test]
fn test_select_scram_fallback_without_binding() {
    let mechanisms = vec![
        "SCRAM-SHA-256".to_string(),
        "SCRAM-SHA-256-PLUS".to_string(),
    ];
    let (mechanism, selected_binding) =
        select_scram_mechanism(&mechanisms, None, ScramChannelBindingMode::Prefer).unwrap();
    assert_eq!(mechanism, "SCRAM-SHA-256");
    assert_eq!(selected_binding, None);
}

#[test]
fn test_select_scram_plus_only_requires_binding() {
    let mechanisms = vec!["SCRAM-SHA-256-PLUS".to_string()];
    let err =
        select_scram_mechanism(&mechanisms, None, ScramChannelBindingMode::Prefer).unwrap_err();
    assert!(err.contains("SCRAM-SHA-256-PLUS"));
}

#[test]
fn test_select_scram_require_fails_without_plus() {
    let mechanisms = vec!["SCRAM-SHA-256".to_string()];
    let err = select_scram_mechanism(
        &mechanisms,
        Some(vec![1, 2, 3]),
        ScramChannelBindingMode::Require,
    )
    .unwrap_err();
    assert!(err.contains("channel_binding=require"));
    assert!(err.contains("SCRAM-SHA-256-PLUS"));
}

#[test]
fn test_select_scram_disable_rejects_plus_only() {
    let mechanisms = vec!["SCRAM-SHA-256-PLUS".to_string()];
    let err =
        select_scram_mechanism(&mechanisms, None, ScramChannelBindingMode::Disable).unwrap_err();
    assert!(err.contains("channel_binding=disable"));
}

#[test]
fn test_select_scram_require_fails_without_tls_binding() {
    let mechanisms = vec![
        "SCRAM-SHA-256".to_string(),
        "SCRAM-SHA-256-PLUS".to_string(),
    ];
