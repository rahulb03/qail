//! CTE Depth Benchmark — measures Qail gateway overhead for complex queries.
//!
//! Compares:
//! 1. AST construction + SQL transpilation (pure CPU, no DB)
//! 2. QAIL text parsing + SQL transpilation
//! 3. (If DATABASE_URL is set) Full round-trip through PgDriver
//!
//! Run:
//!   cargo test -p qail-gateway --test bench_cte_depth -- --nocapture
//!
//! With DB round-trip:
//!   DATABASE_URL="postgresql://..." cargo test -p qail-gateway --test bench_cte_depth -- --nocapture
#![cfg(feature = "manual-tests")]

use qail_core::prelude::*;
use std::time::{Duration, Instant};

const ITERATIONS: usize = 1_000;
const WARMUP: usize = 100;
const CTE_DEPTHS: &[usize] = &[0, 1, 2, 3, 5, 8, 10];

// ── Query builders ──────────────────────────────────────────────────

/// Build a CTE chain of `depth` CTEs, each referencing the previous.
///
/// depth=0: plain `SELECT id, title, price FROM routes WHERE active = true LIMIT 100`
/// depth=1: WITH cte_0 AS (SELECT ...) SELECT * FROM cte_0
/// depth=3: WITH cte_0 AS (...), cte_1 AS (SELECT * FROM cte_0 WHERE ...), ...
#[allow(unused_assignments)]
fn build_cte_query(depth: usize) -> Qail {
    // Base query: a realistic filtered select
    let base = Qail::get("routes")
        .columns([
            "id",
            "title",
            "origin",
            "destination",
            "price",
            "operator_id",
        ])
        .eq("active", Value::Bool(true))
        .limit(100);

    if depth == 0 {
        return base;
    }

    // Build CTE chain
    let mut cmd = base;
    let mut prev_cte_name = String::new();

    for i in 0..depth {
        let cte_name = format!("cte_{}", i);
        if i == 0 {
            // First CTE wraps the base query
            cmd = Qail::get(&cte_name)
                .columns([
                    "id",
                    "title",
                    "origin",
                    "destination",
                    "price",
                    "operator_id",
                ])
                .with(&cte_name, cmd);
        } else {
            // Subsequent CTEs reference the previous one with added filter
            let inner = Qail::get(&prev_cte_name)
                .columns([
                    "id",
                    "title",
                    "origin",
                    "destination",
                    "price",
                    "operator_id",
                ])
                .gt("price", Value::Int(i as i64 * 100));

            cmd = Qail::get(&cte_name)
                .columns([
                    "id",
                    "title",
                    "origin",
                    "destination",
                    "price",
                    "operator_id",
                ])
                .with(&cte_name, inner)
                .with_cte(cmd.ctes.into_iter().next().unwrap());

            // Rebuild: attach all existing CTEs to the new outer query
            let mut new_cmd = Qail::get(&cte_name).columns([
                "id",
                "title",
                "origin",
                "destination",
                "price",
                "operator_id",
            ]);

            // Build all CTEs fresh
            let mut ctes_so_far: Vec<CTEDef> = Vec::new();

            // cte_0 = base query
            let base_q = Qail::get("routes")
                .columns([
                    "id",
                    "title",
                    "origin",
                    "destination",
                    "price",
                    "operator_id",
                ])
                .eq("active", Value::Bool(true))
                .limit(100);
            ctes_so_far.push(base_q.to_cte("cte_0"));

            // cte_1..cte_i each references the previous
            for j in 1..=i {
                let prev = format!("cte_{}", j - 1);
                let q = Qail::get(&prev)
                    .columns([
                        "id",
                        "title",
                        "origin",
                        "destination",
                        "price",
                        "operator_id",
                    ])
                    .gt("price", Value::Int(j as i64 * 100));
                ctes_so_far.push(q.to_cte(format!("cte_{}", j)));
            }

            for c in ctes_so_far {
                new_cmd = new_cmd.with_cte(c);
            }
            cmd = new_cmd;
        }
        prev_cte_name = cte_name;
    }

    cmd
}

/// Generate equivalent QAIL text for parsing benchmark.
/// Uses the text format that the parser accepts.
fn build_cte_text(_depth: usize) -> String {
    // CTE syntax isn't available in the text parser, so we measure
    // parse + transpile of the base query and compare it against the
    // AST builder path.
    "get routes fields id, title, origin, destination, price, operator_id where active = true limit 100".to_string()
}

// ── Stats ───────────────────────────────────────────────────────────

struct Stats {
    min: Duration,
    max: Duration,
    avg: Duration,
    p50: Duration,
    p95: Duration,
    p99: Duration,
}

fn compute_stats(times: &mut [Duration]) -> Stats {
    times.sort();
    let n = times.len();
    let total: Duration = times.iter().sum();
    Stats {
        min: times[0],
        max: times[n - 1],
        avg: total / n as u32,
        p50: times[n / 2],
        p95: times[(n as f64 * 0.95) as usize],
        p99: times[(n as f64 * 0.99) as usize],
    }
}

fn us(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000_000.0
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

// ── Benchmark ───────────────────────────────────────────────────────

#[tokio::test]
async fn bench_cte_depth() {
    println!("\n╔══════════════════════════════════════════════════════════════╗");
    println!("║   CTE DEPTH BENCHMARK — QAIL Gateway Overhead              ║");
    println!(
        "║   {} iterations per depth, {} warmup                     ║",
        ITERATIONS, WARMUP
    );
    println!("╚══════════════════════════════════════════════════════════════╝\n");

    // ── 1. AST Build + Transpile ─────────────────────────────────────
    println!("═══ Phase 1: AST Build → SQL Transpile (pure CPU) ═══\n");
    println!(
        "{:>7} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}  {:>6}",
        "CTEs", "min(μs)", "avg(μs)", "p50(μs)", "p95(μs)", "p99(μs)", "max(μs)", "SQL len"
    );

    for &depth in CTE_DEPTHS {
        // Warmup
        for _ in 0..WARMUP {
            let q = build_cte_query(depth);
            let _ = std::hint::black_box(q.to_sql());
        }

        // Measure
        let mut times = Vec::with_capacity(ITERATIONS);
        let mut sql_len = 0;
        for _ in 0..ITERATIONS {
            let start = Instant::now();
            let q = build_cte_query(depth);
            let sql = q.to_sql();
            let elapsed = start.elapsed();
            sql_len = sql.len();
            times.push(elapsed);
        }

        let s = compute_stats(&mut times);
        println!(
            "{:>7} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>10.1}  {:>6}",
            depth,
            us(s.min),
            us(s.avg),
            us(s.p50),
            us(s.p95),
            us(s.p99),
            us(s.max),
            sql_len
        );
    }

    // ── 2. Text Parse + Transpile ────────────────────────────────────
    println!("\n═══ Phase 2: QAIL Text → Parse → SQL (includes parser cost) ═══\n");
    println!(
        "{:>7} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "depth", "min(μs)", "avg(μs)", "p50(μs)", "p95(μs)", "p99(μs)"
    );

    for &depth in &[0usize] {
        let text = build_cte_text(depth);

        // Warmup
        for _ in 0..WARMUP {
            let q = qail_core::parser::parse(&text).unwrap();
            let _ = std::hint::black_box(q.to_sql());
        }

        // Measure
        let mut times = Vec::with_capacity(ITERATIONS);
        for _ in 0..ITERATIONS {
            let start = Instant::now();
            let q = qail_core::parser::parse(&text).unwrap();
            let _sql = q.to_sql();
            let elapsed = start.elapsed();
            times.push(elapsed);
        }

        let s = compute_stats(&mut times);
