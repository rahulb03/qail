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
