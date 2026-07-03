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
