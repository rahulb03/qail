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
    if cmds.is_empty() || iterations == 0 {
        return Err("profile requires non-empty cmds and iterations > 0".to_string());
    }

    let mut prepared_names: HashMap<String, String> = HashMap::new();
    for cmd in cmds {
        let (sql, _params) =
            AstEncoder::encode_cmd_sql(cmd).map_err(|e| format!("encode_cmd_sql warmup: {e}"))?;
        let stmt_name = stmt_name_from_sql(&sql);
        prepared_names.entry(stmt_name).or_insert(sql);
    }

    let mut encode_total = Duration::ZERO;
    let mut lookup_total = Duration::ZERO;
    let mut bind_exec_total = Duration::ZERO;

    for _ in 0..iterations {
        let mut encoded: Vec<(String, Vec<Option<Vec<u8>>>)> = Vec::with_capacity(cmds.len());

        let t = Instant::now();
        for cmd in cmds {
            let v = AstEncoder::encode_cmd_sql(cmd)
                .map_err(|e| format!("encode_cmd_sql trace loop: {e}"))?;
            encoded.push(v);
        }
        encode_total += t.elapsed();

        let mut stmt_params: Vec<(String, Vec<Option<Vec<u8>>>)> = Vec::with_capacity(cmds.len());
        let t = Instant::now();
        for (sql, params) in encoded {
            let stmt_name = stmt_name_from_sql(&sql);
            if !prepared_names.contains_key(&stmt_name) {
                prepared_names.insert(stmt_name.clone(), sql);
            }
            stmt_params.push((stmt_name, params));
        }
        lookup_total += t.elapsed();

        let t = Instant::now();
        let mut buf = Vec::<u8>::with_capacity(cmds.len() * 64);
        for (stmt_name, params) in &stmt_params {
            let bind = PgEncoder::encode_bind("", stmt_name, params).map_err(|e| e.to_string())?;
            let exec = PgEncoder::try_encode_execute("", 0).map_err(|e| e.to_string())?;
            buf.extend_from_slice(&bind);
            buf.extend(exec);
        }
        buf.extend(PgEncoder::encode_sync());
        std::hint::black_box(buf.len());
        bind_exec_total += t.elapsed();
    }

    let q_count = (cmds.len() * iterations) as f64;
    let encode_ns = encode_total.as_nanos() as f64 / q_count;
    let lookup_ns = lookup_total.as_nanos() as f64 / q_count;
    let bind_ns = bind_exec_total.as_nanos() as f64 / q_count;

    Ok(ClientHotProfile {
        encode_sql_ns_per_q: encode_ns,
        lookup_ns_per_q: lookup_ns,
        bind_exec_ns_per_q: bind_ns,
        total_ns_per_q: encode_ns + lookup_ns + bind_ns,
    })
}

fn run_libpq_pipeline_benchmark() -> Result<f64, String> {
    unsafe {
        let conninfo =
            CString::new("host=localhost port=5432 user=orion dbname=example_staging").unwrap();
        let conn = PQconnectdb(conninfo.as_ptr());

        if PQstatus(conn) != CONNECTION_OK {
            let err = CStr::from_ptr(PQerrorMessage(conn)).to_str().unwrap();
            return Err(format!("libpq connection failed: {}", err));
        }

        if PQsetnonblocking(conn, 1) != 0 {
            return Err("Failed to set non-blocking mode".to_string());
        }

        // SAME query as fifty_million.rs: SELECT id, name FROM harbors LIMIT $1
        let stmt_name = CString::new("bench_stmt").unwrap();
        let query = CString::new("SELECT id, name FROM harbors LIMIT $1").unwrap();
        let res = PQprepare(conn, stmt_name.as_ptr(), query.as_ptr(), 1, ptr::null());
        PQclear(res);

        // SAME params as fifty_million.rs: limit values 1-10 cycling
        let param_strings: Vec<CString> = (1..=BATCH_SIZE)
            .map(|i| CString::new(((i % 10) + 1).to_string()).unwrap())
            .collect();

        let mut total_time = std::time::Duration::ZERO;

        for _ in 0..ITERATIONS {
            if PQenterPipelineMode(conn) != 1 {
                return Err("Failed to enter pipeline mode".to_string());
            }

            let start = Instant::now();

            // Send all queries
            for param_cstr in &param_strings {
                let param_values = [param_cstr.as_ptr()];
                let param_lengths = [0i32];
                let param_formats = [0i32];

                PQsendQueryPrepared(
                    conn,
                    stmt_name.as_ptr(),
                    1,
                    param_values.as_ptr(),
                    param_lengths.as_ptr(),
                    param_formats.as_ptr(),
                    0,
                );
            }

            PQpipelineSync(conn);
            while PQflush(conn) > 0 {}
