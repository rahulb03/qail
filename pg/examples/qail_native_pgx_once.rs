//! Single-run native-QAIL benchmark for ABBA orchestration.
//!
//! QAIL uses native AST/DSL APIs here. This is intentionally separate from
//! `qail_pgx_modes_once.rs`, which benchmarks raw-SQL driver paths.

use bytes::{Bytes, BytesMut};
use qail_core::ast::Qail;
use qail_core::ast::builders::{count, count_filter, eq as cond_eq, max, sum};
use qail_pg::protocol::AstEncoder;
use qail_pg::{
    ConnectOptions, PgBytesRow, PgConnection, PgEncoder, PgPool, PgRow, PoolConfig, TlsMode,
};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Barrier;
use tokio::task::JoinSet;

const POINT_TOTAL_QUERIES: usize = 10_000;
const POINT_ITERATIONS: usize = 5;
const WIDE_ROWS_TOTAL_QUERIES: usize = 100;
const WIDE_ROWS_ITERATIONS: usize = 3;
const LARGE_ROWS_TOTAL_QUERIES: usize = 20;
const LARGE_ROWS_ITERATIONS: usize = 2;
const MANY_PARAMS_TOTAL_QUERIES: usize = 5_000;
const MANY_PARAMS_ITERATIONS: usize = 5;
const AGGREGATE_TOTAL_QUERIES: usize = 2000;
const AGGREGATE_ITERATIONS: usize = 3;
const MANY_PARAMS_PARAM_COUNT: usize = 32;
const POOL_SIZE: usize = 10;
const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 1099511628211;
const BENCH_PAYLOAD_TARGET_ROWS: usize = 20_000;
const BENCH_MANY_PARAMS_TARGET_ROWS: usize = 512;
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
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "single" => Ok(Self::Single),
            "pipeline" => Ok(Self::Pipeline),
            "pool10" | "pool" => Ok(Self::Pool10),
            "latency" | "lat" => Ok(Self::Latency),
            other => Err(format!(
                "unknown mode '{}' (expected single | pipeline | pool10 | latency)",
                other
            )),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Workload {
    Point,
    WideRows,
    LargeRows,
    ManyParams,
    Aggregate,
}

impl Workload {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "point" | "lookup" => Ok(Self::Point),
            "wide_rows" | "wide" => Ok(Self::WideRows),
            "large_rows" | "large" => Ok(Self::LargeRows),
            "many_params" | "params" => Ok(Self::ManyParams),
            "aggregate" | "server_heavy" | "agg" => Ok(Self::Aggregate),
            other => Err(format!(
                "unknown workload '{}' (expected point | wide_rows | large_rows | many_params | aggregate)",
                other
            )),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ResultMode {
    PointRows,
    WideRows,
    ScalarInt,
    AggregateScalars,
}

#[derive(Clone, Copy, Debug)]
struct WorkloadSpec {
    workload: Workload,
    name: &'static str,
    total_queries: usize,
    iterations: usize,
    latency_samples: usize,
    result_mode: ResultMode,
    requires_payload: bool,
    requires_many_params: bool,
}

impl WorkloadSpec {
    fn new(workload: Workload) -> Self {
        let spec = match workload {
            Workload::Point => Self {
                workload,
                name: "point",
                total_queries: POINT_TOTAL_QUERIES,
                iterations: POINT_ITERATIONS,
                latency_samples: 2_000,
                result_mode: ResultMode::PointRows,
                requires_payload: false,
                requires_many_params: false,
            },
            Workload::WideRows => Self {
                workload,
                name: "wide_rows",
                total_queries: WIDE_ROWS_TOTAL_QUERIES,
                iterations: WIDE_ROWS_ITERATIONS,
                latency_samples: 120,
                result_mode: ResultMode::WideRows,
                requires_payload: true,
                requires_many_params: false,
            },
            Workload::LargeRows => Self {
                workload,
                name: "large_rows",
                total_queries: LARGE_ROWS_TOTAL_QUERIES,
                iterations: LARGE_ROWS_ITERATIONS,
                latency_samples: 40,
                result_mode: ResultMode::WideRows,
                requires_payload: true,
                requires_many_params: false,
            },
            Workload::ManyParams => Self {
                workload,
                name: "many_params",
                total_queries: MANY_PARAMS_TOTAL_QUERIES,
                iterations: MANY_PARAMS_ITERATIONS,
                latency_samples: 2_000,
                result_mode: ResultMode::ScalarInt,
                requires_payload: false,
                requires_many_params: true,
            },
            Workload::Aggregate => Self {
                workload,
                name: "aggregate",
                total_queries: AGGREGATE_TOTAL_QUERIES,
                iterations: AGGREGATE_ITERATIONS,
                latency_samples: 120,
                result_mode: ResultMode::AggregateScalars,
                requires_payload: true,
                requires_many_params: false,
            },
        };

        spec.with_env_scale()
    }

    fn with_env_scale(mut self) -> Self {
        let scale = env_usize("QAIL_BENCH_SCALE").unwrap_or(1).max(1);
        self.total_queries = self.total_queries.saturating_mul(scale);
        self.latency_samples = self.latency_samples.saturating_mul(scale);
        self
    }
}

#[derive(Clone, Debug)]
enum BenchInput {
    Id(i64),
    Limit(i64),
    ManyParams(Vec<i64>),
}

#[derive(Clone, Copy, Debug, Default)]
struct BatchStats {
    completed: usize,
    rows: usize,
    bytes: usize,
    checksum: u64,
}

impl BatchStats {
    fn add(&mut self, other: Self) {
        self.completed += other.completed;
        self.rows += other.rows;
        self.bytes += other.bytes;
        self.checksum = self.checksum.wrapping_add(other.checksum);
    }
}

#[derive(Clone, Copy, Debug)]
struct BenchmarkResult {
    qps: f64,
    rows_per_sec: Option<f64>,
    mib_per_sec: Option<f64>,
    checksum: u64,
}

#[derive(Clone, Copy, Debug)]
struct LatencyResult {
    avg_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
}

#[derive(Clone, Debug)]
struct PreparedBatch {
    sql: String,
    params_batch: Vec<Vec<Option<Vec<u8>>>>,
}

#[derive(Clone, Debug)]
struct PreparedSinglesWireBatch {
    wires: Vec<Bytes>,
}

#[derive(Clone, Debug, Default)]
struct SingleProfile {
    send: Duration,
    consume: Duration,
    calls: usize,
}

impl SingleProfile {
    fn record(&mut self, send: Duration, consume: Duration) {
        self.send += send;
        self.consume += consume;
        self.calls += 1;
    }
}
