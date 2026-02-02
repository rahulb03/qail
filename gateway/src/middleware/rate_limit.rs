use axum::{
    extract::State,
    http::Request,
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::RwLock;

use super::ApiError;

/// Token bucket rate limiter.
#[derive(Debug)]
pub struct RateLimiter {
    /// Requests per second.
    rate: f64,
    /// Maximum burst capacity.
    burst: u32,
    /// Per-key buckets.
    buckets: RwLock<HashMap<String, TokenBucket>>,
    /// Max number of tracked keys to prevent unbounded growth.
    max_buckets: usize,
}

#[derive(Debug)]
struct TokenBucket {
    tokens: f64,
    last_update: Instant,
}

impl RateLimiter {
    /// Create a new rate limiter.
    ///
    /// - `rate`: requests per second
    /// - `burst`: maximum burst capacity
    pub fn new(rate: f64, burst: u32) -> Arc<Self> {
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            0.0
        };

        Arc::new(Self {
            rate,
            burst,
            buckets: RwLock::new(HashMap::new()),
            max_buckets: 100_000,
        })
    }

    /// Check if request is allowed (returns remaining tokens).
    // Keep the established public Result shape; callers only distinguish
    // allowed from rate-limited and there is no additional error state to carry.
    #[allow(clippy::result_unit_err)]
    pub async fn check(&self, key: &str) -> Result<u32, ()> {
        let now = Instant::now();
        let mut buckets = self.buckets.write().await;

        if !buckets.contains_key(key)
            && buckets.len() >= self.max_buckets
            && let Some(oldest_key) = buckets
                .iter()
                .min_by_key(|(_, b)| b.last_update)
                .map(|(k, _)| k.clone())
        {
            buckets.remove(&oldest_key);
        }

        let bucket = buckets
            .entry(key.to_string())
            .or_insert_with(|| TokenBucket {
                tokens: self.burst as f64,
                last_update: now,
            });

        let elapsed = now.duration_since(bucket.last_update).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rate).min(self.burst as f64);
        bucket.last_update = now;

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(bucket.tokens as u32)
        } else {
            Err(())
        }
    }

    /// Clean up old buckets (call periodically).
    pub async fn cleanup(&self, max_age: Duration) {
        let now = Instant::now();
        let mut buckets = self.buckets.write().await;
        buckets.retain(|_, bucket| now.duration_since(bucket.last_update) < max_age);
    }
}

fn trust_proxy_headers() -> bool {
    static TRUST_PROXY_HEADERS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRUST_PROXY_HEADERS.get_or_init(|| {
        std::env::var("QAIL_TRUST_PROXY_HEADERS")
            .map(|v| {
                let n = v.trim().to_ascii_lowercase();
                n == "1" || n == "true" || n == "yes"
            })
            .unwrap_or(false)
    })
}

fn parse_proxy_ip_key(value: &str) -> Option<String> {
    let ip = value.trim().parse::<IpAddr>().ok()?;
    Some(ip.to_string())
}

fn first_forwarded_for_ip_key(value: &str) -> Option<String> {
    value.split(',').find_map(parse_proxy_ip_key)
}

fn client_ip_key(request: &Request<axum::body::Body>) -> String {
    if let Some(ci) = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        return ci.0.ip().to_string();
