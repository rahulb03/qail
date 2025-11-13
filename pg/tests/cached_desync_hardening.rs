//! Cached prepared-statement desync hardening tests.
//!
//! These tests verify fail-closed behavior and cache invalidation when the
//! server returns unexpected or malformed protocol sequences.

use qail_core::ast::Qail;
use qail_pg::protocol::PROTOCOL_VERSION_3_2;
use qail_pg::{PgConnection, PgDriver};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn mock_listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

async fn read_startup_message(sock: &mut TcpStream) {
    let mut len_buf = [0u8; 4];
    sock.read_exact(&mut len_buf).await.unwrap();
    let len = u32::from_be_bytes(len_buf) as usize;
    assert!(len >= 8, "StartupMessage must be at least 8 bytes");

    let mut rest = vec![0u8; len - 4];
    sock.read_exact(&mut rest).await.unwrap();
    let version = i32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]);
    assert_eq!(
        version, PROTOCOL_VERSION_3_2,
        "Expected default protocol 3.2 StartupMessage"
    );
}

async fn read_frontend_msg_types_until_sync(sock: &mut TcpStream) -> Vec<u8> {
    let mut types = Vec::new();
    loop {
        let mut head = [0u8; 5];
        sock.read_exact(&mut head).await.unwrap();
        let msg_type = head[0];
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        assert!(len >= 4, "frontend frame length must be >= 4");
        let payload_len = len - 4;
        let mut payload = vec![0u8; payload_len];
        sock.read_exact(&mut payload).await.unwrap();
        types.push(msg_type);
        if msg_type == b'S' {
            break;
        }
    }
    types
}

async fn read_frontend_frame(sock: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut head = [0u8; 5];
    sock.read_exact(&mut head).await.unwrap();
    let msg_type = head[0];
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    assert!(len >= 4, "frontend frame length must be >= 4");
    let payload_len = len - 4;
    let mut payload = vec![0u8; payload_len];
    sock.read_exact(&mut payload).await.unwrap();
    (msg_type, payload)
}

fn backend_frame(msg_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + payload.len());
    out.push(msg_type);
    out.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn auth_ok() -> Vec<u8> {
    backend_frame(b'R', &0i32.to_be_bytes())
}

fn ready_idle() -> Vec<u8> {
    backend_frame(b'Z', b"I")
}

fn backend_key_data() -> Vec<u8> {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&1234i32.to_be_bytes());
    payload.extend_from_slice(&5678i32.to_be_bytes());
    backend_frame(b'K', &payload)
}

fn parse_complete() -> Vec<u8> {
    backend_frame(b'1', &[])
}

fn bind_complete() -> Vec<u8> {
    backend_frame(b'2', &[])
}

fn command_complete(tag: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(tag.len() + 1);
    payload.extend_from_slice(tag.as_bytes());
    payload.push(0);
    backend_frame(b'C', &payload)
}

fn malformed_command_complete_without_nul() -> Vec<u8> {
    backend_frame(b'C', b"SELECT 1")
}

fn malformed_ready_for_query_with_trailing_status() -> Vec<u8> {
    backend_frame(b'Z', b"II")
}

fn data_row_zero_cols() -> Vec<u8> {
    backend_frame(b'D', &0i16.to_be_bytes())
}

fn malformed_data_row_missing_column_length() -> Vec<u8> {
    backend_frame(b'D', &1i16.to_be_bytes())
}
