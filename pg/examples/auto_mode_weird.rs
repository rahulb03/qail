//! Weird/edge-case live-DB validation for auto count mode.
//!
//! Runs:
//! - boundary-size checks around auto thresholds
//! - pool slot-pressure fallback checks
//! - concurrent mixed-size workload checks
//!
//! Usage:
//!   cargo run --release -p qail-pg --example auto_mode_weird
//!   WEIRD_WORKERS=10 WEIRD_ITERS=40 cargo run --release -p qail-pg --example auto_mode_weird

use qail_core::ast::Qail;
use qail_pg::{AutoCountPath, PgDriver, PgPool, PoolConfig, TlsMode};
use std::collections::BTreeMap;
use std::error::Error;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::task::JoinSet;

type AnyErr = Box<dyn Error + Send + Sync>;
type AnyRes<T> = Result<T, AnyErr>;

fn build_batch(size: usize, seed: usize) -> Vec<Qail> {
    (0..size)
        .map(|i| {
            let id = (((seed + i) % 10_000) + 1) as i64;
            Qail::get("harbors").columns(["id", "name"]).eq("id", id)
        })
        .collect()
}

fn path_label(path: AutoCountPath) -> &'static str {
    match path {
        AutoCountPath::SingleCached => "single_cached",
        AutoCountPath::PipelineOneShot => "pipeline_oneshot",
        AutoCountPath::PipelineCached => "pipeline_cached",
        AutoCountPath::PoolParallel => "pool_parallel",
    }
}

fn parse_env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

async fn assert_driver_case(
    driver: &mut PgDriver,
    size: usize,
    expected: AutoCountPath,
    seed: usize,
) -> AnyRes<()> {
    let batch = build_batch(size, seed);
    let (completed, plan) = driver.execute_count_auto_with_plan(&batch).await?;
    if completed != batch.len() {
        return Err(format!(
            "driver completed mismatch: got {}, want {}",
            completed,
            batch.len()
        )
        .into());
    }
    if plan.path != expected {
        return Err(format!(
            "driver plan mismatch for size {}: got {:?}, expected {:?}",
            size, plan.path, expected
        )
        .into());
    }
    Ok(())
}

async fn assert_pool_case_min(
    pool: &PgPool,
    size: usize,
    min_expected: &[AutoCountPath],
    seed: usize,
) -> AnyRes<AutoCountPath> {
    let batch = build_batch(size, seed);
    let (completed, plan) = pool.execute_count_auto_with_plan(&batch).await?;
    if completed != batch.len() {
        return Err(format!(
            "pool completed mismatch: got {}, want {}",
            completed,
            batch.len()
        )
        .into());
    }
    if !min_expected.contains(&plan.path) {
        return Err(format!(
            "pool plan mismatch for size {}: got {:?}, expected one of {:?}",
            size, plan.path, min_expected
        )
        .into());
    }
    Ok(plan.path)
}

#[tokio::main]
#[allow(deprecated)]
async fn main() -> AnyRes<()> {
    let workers = parse_env_usize("WEIRD_WORKERS", 8);
    let iters = parse_env_usize("WEIRD_ITERS", 30);

    println!("🧪 QAIL auto-mode weird test");
    println!("============================");
    println!(
        "DB: 127.0.0.1:5432/example_staging user=orion workers={} iters={}",
        workers, iters
    );

    let mut driver = PgDriver::connect("127.0.0.1", 5432, "orion", "example_staging").await?;
    let pool_cfg = PoolConfig::new("127.0.0.1", 5432, "orion", "example_staging")
        .max_connections(6)
        .min_connections(6)
        .tls_mode(TlsMode::Disable);
