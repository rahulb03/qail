//! Single-run QAIL mode benchmark for ABBA orchestration.
//!
//! Usage:
//!   cargo run --release -p qail-pg --example qail_pgx_modes_once -- single --plain
//!   cargo run --release -p qail-pg --example qail_pgx_modes_once -- pipeline --plain
//!   cargo run --release -p qail-pg --example qail_pgx_modes_once -- pool10 --plain
//!   cargo run --release -p qail-pg --example qail_pgx_modes_once -- single --workload wide_rows --plain
//!   cargo run --release -p qail-pg --example qail_pgx_modes_once -- pipeline --workload many_params --plain
//!   cargo run --release -p qail-pg --example qail_pgx_modes_once -- latency --workload monster_cte --plain

use qail_pg::driver::PreparedStatement;
use qail_pg::{
    ConnectOptions, PgBytesRow, PgConnection, PgEncoder, PgPool, PgRow, PoolConfig, TlsMode,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Barrier;
use tokio::task::JoinSet;

const SQL_BY_ID: &str = "SELECT id, name FROM harbors WHERE id = $1";
const WIDE_ROWS_SQL: &str = concat!(
    "SELECT gs AS id, ",
    "('harbor-' || gs)::text AS name, ",
    "repeat(md5(gs::text), 4) AS bio, ",
    "repeat(md5((gs * 17)::text), 3) AS region, ",
    "(gs * 11) AS visits, ",
    "(gs % 2 = 0) AS active, ",
    "round((gs::numeric / 7.0), 3) AS ratio, ",
    "CASE WHEN gs % 5 = 0 THEN NULL ELSE repeat(md5((gs * 3)::text), 2) END AS optional_note ",
    "FROM generate_series(1, $1::int) AS gs"
);
const LARGE_ROWS_SQL: &str = concat!(
    "SELECT id, name, bio, region, visits, active, ratio, optional_note ",
    "FROM qail_bench_payload ",
    "WHERE id <= $1::int ",
    "ORDER BY id"
);
const MONSTER_CTE_SQL: &str = concat!(
    "WITH base AS (",
    "  SELECT id, visits, active, COALESCE(octet_length(optional_note), 0) AS note_len ",
    "  FROM qail_bench_payload ",
    "  WHERE id <= $1::int",
    "), ranked AS (",
    "  SELECT id, visits, note_len, ",
    "         row_number() OVER (ORDER BY visits DESC) AS rn, ",
    "         lag(visits, 1, 0) OVER (ORDER BY visits DESC) AS prev_visits ",
    "  FROM base",
    "), bucketed AS (",
    "  SELECT (id % 32) AS bucket, ",
    "         sum(visits) AS total_visits, ",
    "         max(note_len) AS max_note_len, ",
    "         sum(CASE WHEN active THEN 1 ELSE 0 END) AS active_count ",
    "  FROM base ",
    "  GROUP BY 1",
    "), joined AS (",
    "  SELECT r.id, r.visits, r.prev_visits, r.note_len, ",
    "         b.total_visits, b.max_note_len, b.active_count ",
    "  FROM ranked r ",
    "  JOIN bucketed b ON (r.id % 32) = b.bucket ",
    "  WHERE r.rn <= 256",
    ") ",
    "SELECT (",
    "  COALESCE(sum(visits + prev_visits + note_len), 0)::bigint + ",
    "  COALESCE(max(total_visits), 0)::bigint + ",
    "  COALESCE(max(max_note_len), 0)::bigint + ",
    "  COALESCE(sum(active_count), 0)::bigint",
    ") AS total ",
    "FROM joined"
);
const MANY_PARAMS_PARAM_COUNT: usize = 32;
const MANY_PARAMS_SQL: &str = concat!(
    "SELECT ",
    "$1::int + $2::int + $3::int + $4::int + $5::int + $6::int + $7::int + $8::int + ",
    "$9::int + $10::int + $11::int + $12::int + $13::int + $14::int + $15::int + $16::int + ",
    "$17::int + $18::int + $19::int + $20::int + $21::int + $22::int + $23::int + $24::int + ",
    "$25::int + $26::int + $27::int + $28::int + $29::int + $30::int + $31::int + $32::int ",
    "AS total"
);
const POINT_TOTAL_QUERIES: usize = 10_000;
const POINT_ITERATIONS: usize = 5;
const WIDE_ROWS_TOTAL_QUERIES: usize = 100;
const WIDE_ROWS_ITERATIONS: usize = 3;
const LARGE_ROWS_TOTAL_QUERIES: usize = 20;
const LARGE_ROWS_ITERATIONS: usize = 2;
const MANY_PARAMS_TOTAL_QUERIES: usize = 5_000;
const MANY_PARAMS_ITERATIONS: usize = 5;
const MONSTER_CTE_TOTAL_QUERIES: usize = 20;
const MONSTER_CTE_ITERATIONS: usize = 2;
const POOL_SIZE: usize = 10;
const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 1099511628211;
const BENCH_PAYLOAD_TARGET_ROWS: usize = 20_000;
const BENCH_SETUP_LOCK_SQL: &str = "SELECT pg_advisory_lock(60119029)";
const BENCH_SETUP_UNLOCK_SQL: &str = "SELECT pg_advisory_unlock(60119029)";
const CREATE_BENCH_PAYLOAD_SQL: &str = concat!(
    "CREATE TABLE IF NOT EXISTS qail_bench_payload (",
    "id INTEGER PRIMARY KEY, ",
    "name TEXT NOT NULL, ",
    "bio TEXT NOT NULL, ",
    "region TEXT NOT NULL, ",
    "visits INTEGER NOT NULL, ",
    "active BOOLEAN NOT NULL, ",
    "ratio NUMERIC(12, 3) NOT NULL, ",
    "optional_note TEXT NULL",
    ")"
);

#[derive(Clone, Copy, Debug)]
enum Mode {
    Single,
    Pipeline,
    Pool10,
    Latency,
}

impl Mode {
