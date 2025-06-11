use serde::Deserialize;
use std::collections::HashMap;

use super::defaults::*;

#[derive(Debug, Clone, Deserialize)]
pub struct GatewayQdrantConfig {
    #[serde(default = "default_qdrant_url")]
    pub url: String,
    pub grpc: Option<String>,
    #[serde(default = "default_qdrant_max_connections")]
    pub max_connections: usize,
    #[serde(default)]
    pub tls: Option<bool>,
}

impl GatewayQdrantConfig {
    pub fn to_core_config(&self) -> qail_core::config::QdrantConfig {
        qail_core::config::QdrantConfig {
            url: self.url.clone(),
            grpc: self.grpc.clone(),
            max_connections: self.max_connections,
            tls: self.tls,
        }
    }
}

impl From<qail_core::config::QdrantConfig> for GatewayQdrantConfig {
    fn from(value: qail_core::config::QdrantConfig) -> Self {
        Self {
            url: value.url,
            grpc: value.grpc,
            max_connections: value.max_connections,
            tls: value.tls,
        }
    }
}

fn default_qdrant_url() -> String {
    "http://localhost:6334".to_string()
}

fn default_qdrant_max_connections() -> usize {
    10
}

/// Main gateway configuration
#[derive(Debug, Clone, Deserialize)]
pub struct GatewayConfig {
    /// Database connection URL
    pub database_url: String,

    /// Path to schema file (optional)
    pub schema_path: Option<String>,

    /// Path to policies file (optional)
    pub policy_path: Option<String>,

    /// Path to native vertical access policy file (optional).
    #[serde(default)]
    pub access_policy_path: Option<String>,

    /// Server bind address
    pub bind_address: String,

    /// Enable CORS
    #[serde(default = "default_true")]
    pub cors_enabled: bool,

    /// Allowed CORS origins. Empty = fail-closed (no origins allowed).
    /// Example: `["https://app.qail.io", "https://staging.qail.io"]`
    #[serde(default)]
    pub cors_allowed_origins: Vec<String>,

    /// SECURITY (M1): When true, reject startup if `cors_allowed_origins` is empty.
    /// Forces explicit origin allowlist for production deployments.
    #[serde(default)]
    pub cors_strict: bool,

    /// SECURITY (E7): Root directory for config files (schema, policy, events).
    /// Paths outside this root are rejected. Default: current working directory.
    #[serde(default)]
    pub config_root: Option<String>,

    /// SECURITY: Require authentication for all request paths by default.
    /// Set to `false` only for explicitly public/demo deployments.
    #[serde(default = "default_require_auth")]
    pub require_auth: bool,

    /// SECURITY (M4): Optional bearer token to protect internal endpoints
    /// (`/metrics`, `/health/internal`). When set, requests must include
    /// `Authorization: Bearer <admin_token>`.
    #[serde(default)]
    pub admin_token: Option<String>,

    /// Allow `access_token` query parameter for WebSocket upgrades.
    /// Disabled by default to avoid bearer token leakage via URLs.
    #[serde(default)]
    pub ws_allow_query_token: bool,

    /// Enable query caching
    #[serde(default = "default_true")]
    pub cache_enabled: bool,

    /// Maximum cache entries
    #[serde(default = "default_cache_max")]
    pub cache_max_entries: usize,

    /// Cache TTL in seconds
    #[serde(default = "default_cache_ttl")]
    pub cache_ttl_seconds: u64,

    /// Path to event triggers config file (optional)
    pub events_path: Option<String>,

    /// Rate limiter: requests per second per IP
    #[serde(default = "default_rate_limit_rate")]
    pub rate_limit_rate: f64,

    /// Rate limiter: maximum burst capacity
    #[serde(default = "default_rate_limit_burst")]
    pub rate_limit_burst: u32,

    /// Maximum number of `?expand=` relations per request (default: 4).
    /// Prevents query explosion from unbounded LEFT JOINs.
    #[serde(default = "default_max_expand_depth")]
    pub max_expand_depth: usize,

    /// Statement timeout in milliseconds (default: 30000 = 30s).
    /// Applied to every RLS-scoped connection. Prevents runaway queries.
    #[serde(default = "default_statement_timeout_ms")]
    pub statement_timeout_ms: u32,

    /// Lock timeout in milliseconds (default: 5000 = 5s).
    /// Prevents queries from waiting indefinitely for row/table locks.
    #[serde(default = "default_lock_timeout_ms")]
    pub lock_timeout_ms: u32,

    /// Maximum rows returned per query (default: 10000).
