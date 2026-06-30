//! RLS pipeline hardening tests.
//!
//! Validates failure-path protocol resync and retry hygiene for
//! `PooledConnection::fetch_all_with_rls*`.

use qail_core::ast::Qail;
use qail_core::rls::RlsContext;
use qail_pg::protocol::PROTOCOL_VERSION_3_2;
use qail_pg::{PgPool, PoolConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Duration, timeout};

/// Session-state scrub appended to every pool release. Pinned here so any
/// change to the release contract shows up in this suite.
const RELEASE_SCRUB_SQL: &str = "CLOSE ALL; \
     SET SESSION AUTHORIZATION DEFAULT; \
     RESET ALL; \
     UNLISTEN *; \
     SELECT pg_advisory_unlock_all(); \
     DISCARD TEMP; \
     DISCARD SEQUENCES";

fn release_commit_sql() -> String {
    format!("COMMIT; {RELEASE_SCRUB_SQL}")
}

fn release_rollback_sql() -> String {
    format!("ROLLBACK; {RELEASE_SCRUB_SQL}")
}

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

fn payload_cstr(payload: &[u8]) -> String {
    let nul = payload
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(payload.len());
    String::from_utf8_lossy(&payload[..nul]).into_owned()
}

fn backend_frame(msg_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + payload.len());
    out.push(msg_type);
    out.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}
