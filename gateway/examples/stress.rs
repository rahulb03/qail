//! Gateway Stress Test
//!
//! Exercises all REST endpoints under high concurrency and reports
//! latency percentiles, throughput, error rates, and cache statistics.
//!
//! # Usage
//!
//! ```bash
//! # Terminal 1: Start the gateway
//! DATABASE_URL="postgres://localhost/qail" cargo run -p qail-gateway --example serve
//!
//! # Terminal 2: Run stress test
//! GATEWAY_URL=http://localhost:8080 cargo run -p qail-gateway --example stress --release
//! ```
//!
//! # Environment Variables
//!
//! - `GATEWAY_URL` — target gateway (default: `http://localhost:8080`)
//! - `STRESS_CONCURRENCY` — base concurrency (default: 50)
//! - `STRESS_DURATION` — per-phase duration in seconds (default: 10)

use hdrhistogram::Histogram;
use reqwest::Client;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

// ============================================================================
// Configuration
// ============================================================================

struct Config {
    base_url: String,
    concurrency: usize,
    duration: Duration,
}

impl Config {
    fn from_env() -> Self {
        Self {
            base_url: std::env::var("GATEWAY_URL")
                .unwrap_or_else(|_| "http://localhost:8080".to_string()),
            concurrency: std::env::var("STRESS_CONCURRENCY")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(50),
            duration: Duration::from_secs(
                std::env::var("STRESS_DURATION")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(10),
            ),
        }
    }
}

// ============================================================================
// Metrics
// ============================================================================

struct PhaseMetrics {
    histogram: Mutex<Histogram<u64>>,
    success: AtomicU64,
    client_errors: AtomicU64,  // 4xx
    server_errors: AtomicU64,  // 5xx
    network_errors: AtomicU64, // connection failures
}

impl PhaseMetrics {
    fn new() -> Self {
        Self {
            histogram: Mutex::new(
                Histogram::<u64>::new_with_bounds(1, 60_000_000, 3).expect("histogram init"),
            ),
            success: AtomicU64::new(0),
            client_errors: AtomicU64::new(0),
            server_errors: AtomicU64::new(0),
            network_errors: AtomicU64::new(0),
        }
    }

    async fn record(&self, duration: Duration, status: Option<u16>) {
        let micros = duration.as_micros() as u64;
        let _ = self.histogram.lock().await.record(micros);

        match status {
            Some(s) if (200..400).contains(&s) => {
                self.success.fetch_add(1, Ordering::Relaxed);
            }
            Some(s) if (400..500).contains(&s) => {
                self.client_errors.fetch_add(1, Ordering::Relaxed);
            }
            Some(_) => {
                self.server_errors.fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.network_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    async fn report(&self, phase_name: &str) {
        let h = self.histogram.lock().await;
        let total = self.success.load(Ordering::Relaxed)
            + self.client_errors.load(Ordering::Relaxed)
            + self.server_errors.load(Ordering::Relaxed)
            + self.network_errors.load(Ordering::Relaxed);

        let ok = self.success.load(Ordering::Relaxed);
        let err_4xx = self.client_errors.load(Ordering::Relaxed);
        let err_5xx = self.server_errors.load(Ordering::Relaxed);
        let err_net = self.network_errors.load(Ordering::Relaxed);

        println!();
        println!("  {}", phase_name);
        println!("  ────────────────────────────────────────────");
        println!(
            "  Requests: {} total | {} ok | {} 4xx | {} 5xx | {} net-err",
            total, ok, err_4xx, err_5xx, err_net
        );

        if !h.is_empty() {
            println!(
                "  Latency:  p50={:.1}ms | p95={:.1}ms | p99={:.1}ms | max={:.1}ms",
                h.value_at_quantile(0.50) as f64 / 1000.0,
                h.value_at_quantile(0.95) as f64 / 1000.0,
                h.value_at_quantile(0.99) as f64 / 1000.0,
                h.max() as f64 / 1000.0,
            );
        }

        if total > 0 {
            let duration_s = h.max() as f64 / 1_000_000.0; // rough estimate
            if duration_s > 0.0 {
                // QPS is better computed from wall clock; we'll use the phase runner's value
            }
        }
    }
}

// ============================================================================
// Phase Runner
// ============================================================================

async fn run_phase<F, Fut>(
    name: &str,
    concurrency: usize,
    duration: Duration,
    client: &Client,
    base_url: &str,
    metrics: &Arc<PhaseMetrics>,
    task_fn: F,
) where
    F: Fn(Client, String, Arc<PhaseMetrics>, u64) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    let start = Instant::now();
    let task_fn = Arc::new(task_fn);

    let mut handles = Vec::with_capacity(concurrency);

    for worker_id in 0..concurrency {
        let client = client.clone();
        let base_url = base_url.to_string();
        let metrics = Arc::clone(metrics);
        let task_fn = Arc::clone(&task_fn);
        let deadline = duration;

        handles.push(tokio::spawn(async move {
            let worker_start = Instant::now();
            let mut iteration = 0u64;
            while worker_start.elapsed() < deadline {
                task_fn(
                    client.clone(),
                    base_url.clone(),
                    Arc::clone(&metrics),
                    worker_id as u64 * 1_000_000 + iteration,
                )
                .await;
                iteration += 1;
            }
        }));
    }

    for h in handles {
        let _ = h.await;
    }

    let wall_time = start.elapsed();
    let total = metrics.success.load(Ordering::Relaxed)
        + metrics.client_errors.load(Ordering::Relaxed)
        + metrics.server_errors.load(Ordering::Relaxed)
        + metrics.network_errors.load(Ordering::Relaxed);

    let qps = total as f64 / wall_time.as_secs_f64();

    metrics.report(name).await;
    println!(
        "  Wall:     {:.2}s | {:.0} QPS",
        wall_time.as_secs_f64(),
        qps
    );
