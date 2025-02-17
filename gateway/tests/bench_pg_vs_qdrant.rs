#![cfg(all(feature = "qdrant", feature = "manual-tests"))]
//! Speed benchmark: PG-only vs Qdrant-only vs Hybrid (Qdrant → PG)
//!
//! Measures raw driver latency for each path and prints a comparison table.
//!
//! Run with:
//!   podman run -d --name qdrant-test -m 256m -p 6333:6333 -p 6334:6334 qdrant/qdrant
//!   DATABASE_URL="postgresql://qail_user@localhost:5432/postgres" \
//!     cargo test -p qail-gateway --test bench_pg_vs_qdrant -- --nocapture

use qail_pg::PgConnection;
use qail_qdrant::Distance as QdrantDistance;
use qail_qdrant::prelude::*;
use std::time::{Duration, Instant};
use url::Url;

const COLLECTION: &str = "bench_vectors";
const TABLE: &str = "bench_routes";
const DIM: u64 = 128;
const NUM_ROUTES: usize = 500;
const ITERATIONS: usize = 200;
const WARMUP: usize = 20;

async fn connect_pg() -> PgConnection {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let parsed = Url::parse(&database_url).expect("valid DATABASE_URL");
    let host = parsed.host_str().expect("database host");
    let port = parsed.port().unwrap_or(5432);
    let user = if parsed.username().is_empty() {
        "postgres"
    } else {
        parsed.username()
    };
    let database = parsed.path().trim_start_matches('/');
    let password = parsed.password();

    PgConnection::connect_with_password(host, port, user, database, password)
        .await
        .expect("Failed to connect to Postgres")
}

/// Deterministic fake embedding from an integer seed.
fn fake_embed(seed: usize) -> Vec<f32> {
    (0..DIM as usize)
        .map(|j| ((seed * 127 + j) as f32 * 0.017).sin())
        .collect()
}

/// Collect timing stats from a slice of durations.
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

#[tokio::test]
#[ignore = "Requires live DATABASE_URL + Qdrant server"]
async fn bench_pg_vs_qdrant() {
    println!("\n╔══════════════════════════════════════════════════════════════╗");
    println!("║   SPEED BENCHMARK: PG vs QDRANT vs HYBRID                 ║");
    println!(
        "║   {} routes, {}-dim vectors, {} iterations              ║",
        NUM_ROUTES, DIM, ITERATIONS
    );
    println!("╚══════════════════════════════════════════════════════════════╝\n");

    // ── Setup ────────────────────────────────────────────────────────
    println!("▸ Setting up...");
    let mut pg = connect_pg().await;
    let mut qd = QdrantDriver::connect("localhost", 6334)
        .await
        .expect("Qdrant: not running");

    // Cleanup
    pg.execute_simple(&format!("DROP TABLE IF EXISTS {} CASCADE", TABLE))
        .await
        .ok();
    let _ = qd.delete_collection(COLLECTION).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Create PG table with index
    pg.execute_simple(&format!(
        "CREATE TABLE {} (
            id INTEGER PRIMARY KEY,
            title TEXT NOT NULL,
            origin TEXT NOT NULL,
            destination TEXT NOT NULL,
            price_idr BIGINT NOT NULL,
            category TEXT NOT NULL
        )",
        TABLE
    ))
    .await
    .unwrap();
    pg.execute_simple(&format!(
        "CREATE INDEX idx_{}_cat ON {} (category)",
        TABLE, TABLE
    ))
    .await
    .ok();

    // Create Qdrant collection
