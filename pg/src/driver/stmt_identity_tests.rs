//! Prepared-statement identity: a statement name is reused only for the SQL it
//! was parsed from.
//!
//! Cache keys are a 64-bit SipHash of the SQL bytes with fixed, public keys, so
//! a collision is constructible offline. These tests forge one by pointing a
//! second SQL at the first SQL's statement, or by occupying the hash-derived
//! server-side name with other SQL, and check that every cached path executes
//! the SQL it was given.
//!
//! Live checks use TEMP tables only:
//!   QAIL_TEST_DB_URL=postgres://... cargo test -p qail-pg --lib stmt_identity -- --ignored

use super::prepared::sql_bytes_hash;
use super::{PgConnection, PgDriver, PgPool, PgResult, PoolConfig, PreparedStatement};
use crate::protocol::{AstEncoder, BackendMessage, PgEncoder};
use bytes::BytesMut;
use qail_core::ast::{Qail, Value};

fn database_url() -> String {
    std::env::var("QAIL_TEST_DB_URL").unwrap_or_else(|_| {
        "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
    })
}

fn encoded_sql(cmd: &Qail) -> String {
    let mut sql = BytesMut::new();
    let mut params = Vec::new();
    assert!(
        AstEncoder::encode_cacheable_cmd_sql_to(cmd, &mut sql, &mut params).expect("encode"),
        "command must take the cached path"
    );
    String::from_utf8(sql.to_vec()).expect("utf-8 SQL")
}

fn cmd_hash(cmd: &Qail) -> u64 {
    sql_bytes_hash(encoded_sql(cmd).as_bytes())
}

/// Statement name the AST cached paths derive from a cache key.
fn ast_stmt_name(hash: u64) -> String {
    format!("qail_{:x}", hash)
}

/// Statement name `query_cached` / `prepare` derive from SQL text.
fn raw_stmt_name(sql: &str) -> String {
    format!("s{:016x}", sql_bytes_hash(sql.as_bytes()))
}

/// `SELECT label ... WHERE id = $1`: one text column.
fn owner_cmd(table: &str) -> Qail {
    Qail::get(table).columns(["label"]).eq("id", 2)
}

/// `SELECT id, label ... WHERE id = $1`: same parameter shape, two columns.
fn victim_cmd(table: &str) -> Qail {
    Qail::get(table).columns(["id", "label"]).eq("id", 2)
}

/// Point `victim`'s cache key at the statement cached for `owner`, as a real
/// 64-bit collision would.
fn forge_cache_collision(conn: &mut PgConnection, owner: &Qail, victim: &Qail) -> String {
    let name = conn
        .stmt_cache
        .peek(&cmd_hash(owner))
        .expect("owner statement cached")
        .to_string();
    conn.stmt_cache.put(cmd_hash(victim), name.clone());
    name
}

/// Parse `sql` under `name` on the server without telling the local cache,
/// as after a cleared local state or a collision on the hash-derived name.
async fn parse_on_server(conn: &mut PgConnection, name: &str, sql: &str) {
    let mut buf = BytesMut::new();
    buf.extend_from_slice(&PgEncoder::try_encode_parse(name, sql, &[]).expect("parse"));
    PgEncoder::encode_sync_to(&mut buf);
    conn.send_bytes(&buf).await.expect("send parse");
    loop {
        match conn.recv().await.expect("recv") {
            BackendMessage::ReadyForQuery(_) => break,
            BackendMessage::ErrorResponse(err) => panic!("server parse failed: {:?}", err),
            _ => {}
        }
    }
}

async fn temp_table(conn: &mut PgConnection) -> PgResult<String> {
    let table = "qail_stmt_identity".to_string();
    conn.execute_simple(&format!(
        "DROP TABLE IF EXISTS pg_temp.{table}; \
         CREATE TEMP TABLE {table} (id integer, label text); \
         INSERT INTO {table} VALUES (1, 'first'), (2, 'second')"
    ))
    .await?;
    Ok(table)
}

fn text_cells(rows: &[super::PgRow]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| {
            (0..row.columns.len())
                .map(|i| row.text(i))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn raw_cells(rows: &[Vec<Option<Vec<u8>>>]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|c| String::from_utf8(c.clone().unwrap_or_default()).expect("utf-8"))
                .collect()
        })
        .collect()
}

fn owner_rows() -> Vec<Vec<String>> {
    vec![vec!["second".to_string()]]
}

fn victim_rows() -> Vec<Vec<String>> {
    vec![vec!["2".to_string(), "second".to_string()]]
}

#[derive(Clone, Copy, Debug)]
enum HandlePath {
    Rows,
    BinaryRows,
    Count,
    Reuse,
    VisitRows,
    VisitBytes,
    VisitFirst,
    VisitFour,
}

const HANDLE_PATHS: [HandlePath; 8] = [
    HandlePath::Rows,
    HandlePath::BinaryRows,
    HandlePath::Count,
    HandlePath::Reuse,
    HandlePath::VisitRows,
    HandlePath::VisitBytes,
    HandlePath::VisitFirst,
    HandlePath::VisitFour,
];

async fn execute_handle_path(
    conn: &mut PgConnection,
    stmt: &PreparedStatement,
    params: &[Option<Vec<u8>>],
    path: HandlePath,
    callbacks: &mut usize,
) -> PgResult<()> {
    match path {
        HandlePath::Rows => conn.query_prepared_single(stmt, params).await.map(|_| ()),
        HandlePath::BinaryRows => conn
            .query_prepared_single_with_result_format(stmt, params, PgEncoder::FORMAT_BINARY)
            .await
            .map(|_| ()),
        HandlePath::Count => conn.query_prepared_single_count(stmt, params).await,
        HandlePath::Reuse => conn
            .query_prepared_single_reuse_with_result_format(stmt, params, PgEncoder::FORMAT_TEXT)
            .await
            .map(|_| ()),
        HandlePath::VisitRows => conn
            .query_prepared_single_reuse_visit_rows_with_result_format(
                stmt,
                params,
                PgEncoder::FORMAT_TEXT,
                |_| {
                    *callbacks += 1;
                    Ok(())
                },
            )
            .await
            .map(|_| ()),
        HandlePath::VisitBytes => conn
            .query_prepared_single_reuse_visit_bytes_rows_with_result_format(
                stmt,
                params,
                PgEncoder::FORMAT_TEXT,
                |_| {
                    *callbacks += 1;
                    Ok(())
                },
            )
            .await
            .map(|_| ()),
        HandlePath::VisitFirst => conn
            .query_prepared_single_reuse_visit_first_column_bytes_with_result_format(
                stmt,
                params,
                PgEncoder::FORMAT_TEXT,
                |_| {
                    *callbacks += 1;
                    Ok(())
                },
            )
            .await
            .map(|_| ()),
        HandlePath::VisitFour => conn
            .query_prepared_single_reuse_visit_first_four_columns_bytes_with_result_format(
                stmt,
                params,
                PgEncoder::FORMAT_TEXT,
                |_| {
                    *callbacks += 1;
                    Ok(())
                },
            )
            .await
            .map(|_| ()),
    }
}

// ── Offline: wire trace against an in-process peer ─────────────────────

#[cfg(unix)]
mod offline {
    use super::*;
    use crate::driver::connection::StatementCache;
    use crate::driver::stream::PgStream;
    use std::collections::{HashMap, VecDeque};
    use std::io::Read;
    use std::num::NonZeroUsize;
    use std::os::unix::net::UnixStream;

    /// The peer end is a plain non-blocking std socket: tokio's `try_read`
    /// reports WouldBlock until the reactor has seen readiness.
    fn peer_driver() -> (PgDriver, UnixStream) {
        let (unix_stream, peer) = UnixStream::pair().expect("unix stream pair");
        unix_stream.set_nonblocking(true).expect("nonblocking");
        peer.set_nonblocking(true).expect("nonblocking");
        let unix_stream = tokio::net::UnixStream::from_std(unix_stream).expect("tokio stream");
        let conn = PgConnection {
            stream: PgStream::Unix(unix_stream),
            buffer: BytesMut::with_capacity(1024),
            write_buf: BytesMut::with_capacity(1024),
            sql_buf: BytesMut::with_capacity(256),
            params_buf: Vec::new(),
            prepared_statements: HashMap::new(),
            stmt_cache: StatementCache::new(NonZeroUsize::new(16).expect("non-zero")),
            column_info_cache: HashMap::new(),
            process_id: 0,
