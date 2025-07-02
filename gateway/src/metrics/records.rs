use axum::{extract::State, response::IntoResponse};
use metrics::{counter, gauge, histogram};
use std::sync::Arc;
use std::time::Instant;

fn constant_time_eq(expected: &str, provided: &str) -> bool {
    if expected.len() != provided.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.as_bytes().iter().zip(provided.as_bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Metrics handler - returns Prometheus format metrics
///
/// SECURITY (M4): When `admin_token` is configured, requires
/// `Authorization: Bearer <token>` to prevent exposing internal metrics.
pub async fn metrics_handler(
    State(state): State<Arc<crate::GatewayState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let Some(expected) = state.config.admin_token.as_deref() else {
        return (
            axum::http::StatusCode::FORBIDDEN,
            "Metrics endpoint disabled: configure admin_token to enable /metrics",
        )
            .into_response();
    };

    let provided = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    match provided {
        Some(token) if constant_time_eq(expected, token) => {}
        _ => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                "Unauthorized: admin_token required",
            )
                .into_response();
        }
    }
    state.prometheus_handle.render().into_response()
}

/// Record a query execution.
///
/// # Arguments
///
/// * `table` - Target table name.
/// * `action` - CRUD action (`get`, `put`, `mod`, `del`).
/// * `duration_ms` - Query execution time in milliseconds.
/// * `success` - Whether the query succeeded.
pub fn record_query(table: &str, action: &str, duration_ms: f64, success: bool) {
    let labels = [
        ("table", table.to_string()),
        ("action", action.to_string()),
        (
            "status",
            if success { "success" } else { "error" }.to_string(),
        ),
    ];

    counter!("qail_queries_total", &labels).increment(1);
    histogram!("qail_query_duration_ms", &labels).record(duration_ms);
}

/// Record pool stats
pub fn record_pool_stats(active: usize, idle: usize, max: usize) {
    gauge!("qail_pool_active_connections").set(active as f64);
    gauge!("qail_pool_idle_connections").set(idle as f64);
    gauge!("qail_pool_max_connections").set(max as f64);
}

/// Record WebSocket connections
pub fn record_ws_connection(connected: bool) {
    if connected {
        counter!("qail_ws_connections_total").increment(1);
        gauge!("qail_ws_active_connections").increment(1.0);
    } else {
        gauge!("qail_ws_active_connections").decrement(1.0);
    }
}

/// Record batch query
pub fn record_batch(query_count: usize, success_count: usize, duration_ms: f64) {
    counter!("qail_batch_queries_total").increment(query_count as u64);
    counter!("qail_batch_success_total").increment(success_count as u64);
    histogram!("qail_batch_duration_ms").record(duration_ms);
}

/// Record cache statistics (call periodically or on each cache access).
///
/// # Arguments
///
/// * `hits` - Total cache hit count.
/// * `misses` - Total cache miss count.
/// * `entries` - Current number of cached entries.
/// * `weighted_bytes` - Estimated memory used by cache entries.
pub fn record_cache_stats(hits: u64, misses: u64, entries: usize, weighted_bytes: u64) {
    counter!("qail_cache_hits_total").absolute(hits);
    counter!("qail_cache_misses_total").absolute(misses);
    gauge!("qail_cache_entries").set(entries as f64);
    gauge!("qail_cache_weighted_bytes").set(weighted_bytes as f64);
}

/// Record a rate limiter rejection
pub fn record_rate_limited() {
    counter!("qail_rate_limited_total").increment(1);
}

/// Record an EXPLAIN cost rejection
pub fn record_explain_rejected(estimated_cost: f64, cost_limit: f64) {
    counter!("qail_explain_rejections_total").increment(1);
    gauge!("qail_last_rejected_cost").set(estimated_cost);
    gauge!("qail_explain_cost_limit").set(cost_limit);
