//! Protocol 3.2 startup negotiation and downgrade behavior tests.

use qail_pg::PgConnection;
use qail_pg::protocol::{PROTOCOL_VERSION_3_0, PROTOCOL_VERSION_3_2};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Duration, timeout};

async fn mock_listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

async fn read_startup_version(sock: &mut TcpStream) -> i32 {
    let mut len_buf = [0u8; 4];
    sock.read_exact(&mut len_buf).await.unwrap();
    let len = u32::from_be_bytes(len_buf) as usize;
    assert!(len >= 8, "StartupMessage must be at least 8 bytes");

    let mut rest = vec![0u8; len - 4];
    sock.read_exact(&mut rest).await.unwrap();
    i32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]])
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

fn negotiate_protocol_version(newest_minor_supported: u16, unrecognized: &[&str]) -> Vec<u8> {
    negotiate_protocol_version_raw(i32::from(newest_minor_supported), unrecognized)
}

fn negotiate_protocol_version_raw(newest_minor_supported: i32, unrecognized: &[&str]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&newest_minor_supported.to_be_bytes());
    payload.extend_from_slice(&(unrecognized.len() as i32).to_be_bytes());
    for name in unrecognized {
        payload.extend_from_slice(name.as_bytes());
        payload.push(0);
    }
    backend_frame(b'v', &payload)
}

fn error_response(code: &str, message: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(b'S');
    payload.extend_from_slice(b"ERROR");
    payload.push(0);
    payload.push(b'C');
    payload.extend_from_slice(code.as_bytes());
    payload.push(0);
    payload.push(b'M');
    payload.extend_from_slice(message.as_bytes());
    payload.push(0);
    payload.push(0);
    backend_frame(b'E', &payload)
}

#[tokio::test]
async fn startup_accepts_negotiate_protocol_version_and_tracks_minor() {
    let (listener, port) = mock_listener().await;

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let version = read_startup_version(&mut sock).await;
        assert_eq!(version, PROTOCOL_VERSION_3_2);

        sock.write_all(&negotiate_protocol_version(
            1,
            &["extra_float_digits", "application_name"],
        ))
        .await
        .unwrap();
        sock.write_all(&auth_ok()).await.unwrap();
        sock.write_all(&ready_idle()).await.unwrap();
        sock.flush().await.unwrap();
    });

    let conn = PgConnection::connect_with_password("127.0.0.1", port, "test_user", "test_db", None)
        .await
        .unwrap();

    assert_eq!(conn.requested_protocol_minor(), 2);
    assert_eq!(conn.negotiated_protocol_minor(), 1);

    server.await.unwrap();
}

#[tokio::test]
async fn startup_accepts_negotiate_protocol_version_full_protocol_value() {
    let (listener, port) = mock_listener().await;

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let version = read_startup_version(&mut sock).await;
        assert_eq!(version, PROTOCOL_VERSION_3_2);

        sock.write_all(&negotiate_protocol_version_raw(PROTOCOL_VERSION_3_0, &[]))
            .await
            .unwrap();
        sock.write_all(&auth_ok()).await.unwrap();
        sock.write_all(&ready_idle()).await.unwrap();
        sock.flush().await.unwrap();
    });

    let conn = PgConnection::connect_with_password("127.0.0.1", port, "test_user", "test_db", None)
        .await
        .unwrap();

    assert_eq!(conn.requested_protocol_minor(), 2);
    assert_eq!(conn.negotiated_protocol_minor(), 0);

    server.await.unwrap();
}
