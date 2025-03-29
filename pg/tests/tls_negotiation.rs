//! TLS SSLRequest Negotiation Tests
//!
//! Mock-server tests for the SSLRequest → S/N preface: `Require` fails
//! closed when the server rejects TLS, `Prefer` falls back to plaintext
//! ONLY on the SSLRequest-rejected sentinel, and a failed TLS handshake
//! after `'S'` propagates without a plaintext retry.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use qail_pg::protocol::PROTOCOL_VERSION_3_2;
use qail_pg::{ConnectOptions, PgConnection, TlsMode};

/// The 8-byte SSLRequest the client must send (code 80877103).
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

async fn mock_listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn options(tls_mode: TlsMode) -> ConnectOptions {
    ConnectOptions {
        tls_mode,
        ..Default::default()
    }
}

/// Assert the listener receives no further connection: a fallback that must
/// not happen would show up here as a second accept.
async fn assert_no_second_connection(listener: &TcpListener) {
    let second = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
    assert!(
        second.is_err(),
        "no plaintext fallback connection may be opened"
    );
}

// ══════════════════════════════════════════════════════════════════════
// TlsMode::Require: server rejects TLS → fail closed, no plaintext retry
// ══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn tls_require_fails_closed_on_server_n() {
    let (listener, port) = mock_listener().await;

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 8];
        sock.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, SSL_REQUEST, "Client must send SSLRequest");
        sock.write_all(b"N").await.unwrap();
        sock.flush().await.unwrap();

        // The client must not answer 'N' with a plaintext StartupMessage
        // on this socket either.
        let mut trailing = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_millis(300), sock.read(&mut trailing)).await;
        match read {
            // Clean close (FIN), reset (client dropped the socket), or
            // silence — all mean no plaintext retry on this socket.
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => {}
            Ok(Ok(n)) => panic!("client wrote {n} byte(s) after 'N' under Require"),
        }

        assert_no_second_connection(&listener).await;
    });

    let result = PgConnection::connect_with_options(
        "127.0.0.1",
        port,
        "test",
        "testdb",
        None,
        options(TlsMode::Require),
    )
    .await;

    assert!(
        result.is_err(),
        "Require must fail when the server rejects TLS"
    );
    let err = result.err().unwrap();
    assert!(
        err.to_string().contains("Server does not support TLS"),
        "unexpected error: {err}"
    );

    server.await.unwrap();
}

// ══════════════════════════════════════════════════════════════════════
// TlsMode::Prefer: server rejects TLS → plaintext retry on a fresh socket
// ══════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn tls_prefer_falls_back_to_plaintext_on_server_n() {
    let (listener, port) = mock_listener().await;

    let server = tokio::spawn(async move {
        // First connection: SSLRequest → 'N'
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 8];
        sock.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, SSL_REQUEST);
        sock.write_all(b"N").await.unwrap();
        sock.flush().await.unwrap();
        drop(sock);

        // Second connection: plaintext StartupMessage
        let (mut sock2, _) = listener.accept().await.unwrap();
        let mut hdr = [0u8; 4];
        sock2.read_exact(&mut hdr).await.unwrap();
