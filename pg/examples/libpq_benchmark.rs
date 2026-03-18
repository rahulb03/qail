//! FAIR Benchmark: QAIL-pg vs libpq Pipeline Mode
//!
//! Uses SAME query as fifty_million.rs for true comparison.
//! Both drivers use wire-level pipelining.

use qail_core::ast::Qail;
use qail_pg::{PgConnection, protocol::AstEncoder, protocol::PgEncoder};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;
use std::time::{Duration, Instant};

// libpq FFI bindings including Pipeline Mode (PostgreSQL 14+)
#[link(name = "pq")]
unsafe extern "C" {
    fn PQconnectdb(conninfo: *const c_char) -> *mut c_void;
    fn PQstatus(conn: *const c_void) -> c_int;
    fn PQfinish(conn: *mut c_void);
    #[allow(dead_code)]
    fn PQexec(conn: *mut c_void, query: *const c_char) -> *mut c_void;
    fn PQclear(res: *mut c_void);
    fn PQresultStatus(res: *const c_void) -> c_int;
    fn PQerrorMessage(conn: *const c_void) -> *const c_char;
    fn PQprepare(
        conn: *mut c_void,
        stmt_name: *const c_char,
        query: *const c_char,
        n_params: c_int,
        param_types: *const u32,
    ) -> *mut c_void;

    // Pipeline Mode API (PostgreSQL 14+)
    fn PQenterPipelineMode(conn: *mut c_void) -> c_int;
    fn PQexitPipelineMode(conn: *mut c_void) -> c_int;
    fn PQpipelineSync(conn: *mut c_void) -> c_int;
    fn PQsendQueryPrepared(
        conn: *mut c_void,
        stmt_name: *const c_char,
        n_params: c_int,
        param_values: *const *const c_char,
        param_lengths: *const c_int,
        param_formats: *const c_int,
        result_format: c_int,
    ) -> c_int;
    fn PQgetResult(conn: *mut c_void) -> *mut c_void;
    fn PQsetnonblocking(conn: *mut c_void, arg: c_int) -> c_int;
    fn PQflush(conn: *mut c_void) -> c_int;
    fn PQconsumeInput(conn: *mut c_void) -> c_int;
    fn PQisBusy(conn: *mut c_void) -> c_int;
}

const CONNECTION_OK: c_int = 0;
#[allow(dead_code)]
const PGRES_TUPLES_OK: c_int = 2;
const PGRES_COMMAND_OK: c_int = 1;
const PGRES_PIPELINE_SYNC: c_int = 10;

// SAME batch size as fifty_million.rs
const BATCH_SIZE: usize = 10_000;
const ITERATIONS: usize = 5;
const TRACE_CLIENT_ITERS: usize = 100;

#[derive(Debug, Clone, Copy)]
struct ClientHotProfile {
    encode_sql_ns_per_q: f64,
    lookup_ns_per_q: f64,
    bind_exec_ns_per_q: f64,
    total_ns_per_q: f64,
}

struct LibpqPreparedCall {
    stmt_idx: usize,
    _param_storage: Vec<Option<CString>>,
    param_values: Vec<*const c_char>,
    param_lengths: Vec<c_int>,
    param_formats: Vec<c_int>,
}

fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    }
}

fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let rank = ((p * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[rank]
}

fn stmt_name_from_sql(sql: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    sql.hash(&mut hasher);
    format!("s{:016x}", hasher.finish())
}

fn profile_qail_ast_cached_client_hot(
    cmds: &[Qail],
    iterations: usize,
) -> Result<ClientHotProfile, String> {
