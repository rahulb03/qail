//! Wire Protocol Hardening Tests
//!
//! Validates byte-level correctness and security of the PostgreSQL
//! wire protocol encoder against adversarial inputs.

use bytes::BytesMut;
use qail_pg::protocol::EncodeError;
use qail_pg::protocol::encoder::{Param, PgEncoder};

// ============================================================================
// MESSAGE TYPE & LENGTH INTEGRITY
// ============================================================================

#[test]
fn query_message_type_is_q() {
    let bytes = PgEncoder::try_encode_query_string("SELECT 1").unwrap();
    assert_eq!(bytes[0], b'Q', "Query message type must be 'Q'");
}

#[test]
fn query_length_accuracy() {
    let sql = "SELECT * FROM users WHERE id = 42";
    let bytes = PgEncoder::try_encode_query_string(sql).unwrap();
    let declared_len = i32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    // declared_len = 4 (itself) + sql.len() + 1 (null terminator)
    assert_eq!(
        declared_len as usize,
        4 + sql.len() + 1,
        "Declared length must match actual content"
    );
    // Total message = 1 (type) + declared_len
    assert_eq!(
        bytes.len(),
        1 + declared_len as usize,
        "Total message size must match"
    );
}

#[test]
fn query_null_terminator_present() {
    let bytes = PgEncoder::try_encode_query_string("SELECT 1").unwrap();
    assert_eq!(
        *bytes.last().unwrap(),
        0,
        "Query string must be null-terminated"
    );
}

#[test]
fn query_empty_string() {
    let bytes = PgEncoder::try_encode_query_string("").unwrap();
    assert_eq!(bytes[0], b'Q');
    let len = i32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    assert_eq!(len, 5, "Empty query: len = 4 (self) + 0 (sql) + 1 (null)");
    assert_eq!(bytes[5], 0, "Null terminator for empty query");
    assert_eq!(bytes.len(), 6);
}

#[test]
fn terminate_message_exact_bytes() {
    let bytes = PgEncoder::encode_terminate();
    assert_eq!(
        bytes.as_ref(),
        &[b'X', 0, 0, 0, 4],
        "Terminate must be exactly 'X' + len(4)"
    );
}

#[test]
fn sync_message_exact_bytes() {
    let bytes = PgEncoder::encode_sync();
    assert_eq!(
        bytes.as_ref(),
        &[b'S', 0, 0, 0, 4],
        "Sync must be exactly 'S' + len(4)"
    );
}

// ============================================================================
// PARSE MESSAGE
// ============================================================================

#[test]
fn parse_message_structure() {
    let bytes = PgEncoder::try_encode_parse("", "SELECT $1", &[]).unwrap();
    assert_eq!(bytes[0], b'P', "Parse message type must be 'P'");
    // After length, first byte should be 0 (unnamed statement null terminator)
    assert_eq!(
        bytes[5], 0,
        "Unnamed statement must be empty null-terminated string"
    );
    // SQL follows: "SELECT $1\0"
    let sql_start = 6;
    let sql_end = sql_start + 9; // "SELECT $1"
    assert_eq!(&bytes[sql_start..sql_end], b"SELECT $1");
    assert_eq!(bytes[sql_end], 0, "SQL must be null-terminated");
}

#[test]
fn parse_with_named_statement() {
    let bytes = PgEncoder::try_encode_parse("my_stmt", "SELECT 1", &[]).unwrap();
    assert_eq!(bytes[0], b'P');
    // Statement name "my_stmt" + null
    assert_eq!(&bytes[5..12], b"my_stmt");
    assert_eq!(bytes[12], 0);
}

#[test]
fn parse_with_param_types() {
    let bytes = PgEncoder::try_encode_parse("", "SELECT $1", &[23]).unwrap(); // 23 = int4
    assert_eq!(bytes[0], b'P');
    // Should set param count to 1 and OID to 23
    let content = &bytes[5..];
    // Find the null after SQL
    let sql_null_pos = content.iter().position(|&b| b == 0).unwrap(); // stmt name
    let sql_start = sql_null_pos + 1;
    let sql_data = &content[sql_start..];
    let sql_null = sql_data.iter().position(|&b| b == 0).unwrap();
    let after_sql = &sql_data[sql_null + 1..];
    // param count (2 bytes)
    let count = i16::from_be_bytes([after_sql[0], after_sql[1]]);
    assert_eq!(count, 1, "Must have 1 param type");
    // OID (4 bytes)
    let oid = u32::from_be_bytes([after_sql[2], after_sql[3], after_sql[4], after_sql[5]]);
    assert_eq!(oid, 23, "OID must be 23 (int4)");
}

// ============================================================================
