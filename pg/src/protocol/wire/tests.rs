//! Wire protocol tests.

use super::backend::MAX_BACKEND_FRAME_LEN;
use super::*;

/// Helper: build a raw wire message from type byte + payload.
fn wire_msg(msg_type: u8, payload: &[u8]) -> Vec<u8> {
    let len = (payload.len() + 4) as u32;
    let mut buf = vec![msg_type];
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(payload);
    buf
}

// ========== Buffer boundary tests ==========

#[test]
fn decode_empty_buffer_returns_error() {
    assert!(BackendMessage::decode(&[]).is_err());
}

#[test]
fn decode_too_short_buffer_returns_error() {
    // 1-4 bytes are all too short for the 5-byte header
    for len in 1..5 {
        let buf = vec![b'Z'; len];
        let result = BackendMessage::decode(&buf);
        assert!(result.is_err(), "Expected error for {}-byte buffer", len);
    }
}

#[test]
fn decode_incomplete_message_returns_error() {
    // Header says length=100 but only 10 bytes present
    let mut buf = vec![b'Z'];
    buf.extend_from_slice(&100u32.to_be_bytes());
    buf.extend_from_slice(&[0u8; 5]); // only 5 payload bytes, need 96
    assert!(
        BackendMessage::decode(&buf)
            .unwrap_err()
            .contains("Incomplete")
    );
}

#[test]
fn decode_oversized_message_returns_error() {
    let mut buf = vec![b'D'];
    buf.extend_from_slice(&((MAX_BACKEND_FRAME_LEN as u32) + 1).to_be_bytes());
    let err = BackendMessage::decode(&buf).unwrap_err();
    assert!(err.contains("Message too large"));
}

#[test]
fn decode_unknown_message_type_returns_error() {
    let buf = wire_msg(b'@', &[0]);
    let result = BackendMessage::decode(&buf);
    assert!(result.unwrap_err().contains("Unknown message type"));
}

// ========== Auth decode tests ==========

#[test]
fn decode_auth_ok() {
    let payload = 0i32.to_be_bytes();
    let buf = wire_msg(b'R', &payload);
    let (msg, consumed) = BackendMessage::decode(&buf).unwrap();
    assert!(matches!(msg, BackendMessage::AuthenticationOk));
    assert_eq!(consumed, buf.len());
}

#[test]
fn decode_auth_ok_with_trailing_bytes_returns_error() {
    let mut payload = 0i32.to_be_bytes().to_vec();
    payload.push(0xAA);
    let buf = wire_msg(b'R', &payload);
    assert!(
        BackendMessage::decode(&buf)
            .unwrap_err()
            .contains("invalid payload length")
    );
}

#[test]
fn decode_auth_payload_too_short() {
    // Auth needs at least 4 bytes for type field
    let buf = wire_msg(b'R', &[0, 0]);
    assert!(
        BackendMessage::decode(&buf)
            .unwrap_err()
            .contains("too short")
    );
}

#[test]
fn decode_auth_cleartext_password() {
    let payload = 3i32.to_be_bytes();
    let buf = wire_msg(b'R', &payload);
    let (msg, _) = BackendMessage::decode(&buf).unwrap();
    assert!(matches!(
        msg,
        BackendMessage::AuthenticationCleartextPassword
    ));
}

#[test]
fn decode_auth_kerberos_v5() {
    let payload = 2i32.to_be_bytes();
    let buf = wire_msg(b'R', &payload);
    let (msg, _) = BackendMessage::decode(&buf).unwrap();
    assert!(matches!(msg, BackendMessage::AuthenticationKerberosV5));
}

