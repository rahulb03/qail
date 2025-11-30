use super::GatewayConfig;
use std::collections::HashMap;

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn default_require_auth() -> bool {
    true
}

pub(super) fn default_cache_max() -> usize {
    1000
}

pub(super) fn default_cache_ttl() -> u64 {
    60
}

pub(super) fn default_rate_limit_rate() -> f64 {
    100.0
}

pub(super) fn default_rate_limit_burst() -> u32 {
    200
}

pub(super) fn default_max_expand_depth() -> usize {
    4
}

pub(super) fn default_statement_timeout_ms() -> u32 {
    30_000
}

pub(super) fn default_lock_timeout_ms() -> u32 {
    5_000
}

pub(super) fn default_max_request_body_bytes() -> usize {
    1_048_576
}

pub(super) fn default_max_result_rows() -> usize {
    10_000
}

pub(super) fn default_explain_mode() -> String {
    "precheck".to_string()
}

pub(super) fn default_explain_max_cost() -> f64 {
    100_000.0
}

pub(super) fn default_explain_max_rows() -> u64 {
    1_000_000
}

pub(super) fn default_explain_depth_threshold() -> usize {
    3
}

pub(super) fn default_explain_cache_ttl() -> u64 {
    300
}

pub(super) fn default_max_concurrent_queries() -> usize {
    10
}

pub(super) fn default_max_tenants() -> usize {
    10_000
}

pub(super) fn default_db_max_waiters_global() -> usize {
    2048
}

pub(super) fn default_db_max_waiters_per_tenant() -> usize {
    64
}

pub(super) fn default_tenant_idle_timeout() -> u64 {
    300
}

pub(super) fn default_max_batch_queries() -> usize {
    100
}

pub(super) fn default_max_query_depth() -> usize {
    5
}

pub(super) fn default_max_query_filters() -> usize {
    20
}

pub(super) fn default_max_query_joins() -> usize {
