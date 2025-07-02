//! JWKS (JSON Web Key Set) key store for JWT key rotation.
//!
//! Supports fetching and caching public keys from a JWKS endpoint (e.g.,
//! `https://auth.example.com/.well-known/jwks.json`), enabling seamless
//! JWT key rotation without gateway restarts.
//!
//! ## Usage
//!
//! Set `JWKS_URL` to enable JWKS-based JWT validation:
//! ```text
//! JWKS_URL=https://auth.example.com/.well-known/jwks.json
//! ```
//!
//! When configured, the gateway will:
//! 1. Fetch the JWKS on startup
//! 2. Cache keys by `kid` (Key ID)
//! 3. Refresh the keyset periodically (default: every 5 minutes)
//! 4. Match incoming JWT `kid` header to the cached keys

use jsonwebtoken::{DecodingKey, jwk::JwkSet};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const DEFAULT_JWKS_REFRESH_SECS: u64 = 300;
const MIN_JWKS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const JWKS_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JWKS_BODY_BYTES: usize = 1024 * 1024;
const MAX_JWT_HEADER_B64_BYTES: usize = 16 * 1024;

/// JWKS key store — caches DecodingKeys fetched from a JWKS endpoint.
#[derive(Clone)]
pub struct JwksKeyStore {
    /// JWKS endpoint URL
    url: String,
    /// Cached keys: kid → DecodingKey
    keys: Arc<RwLock<HashMap<String, DecodingKey>>>,
    /// Refresh interval
    refresh_interval: Duration,
}

impl JwksKeyStore {
    /// Create a new JWKS key store from a URL.
    ///
    /// Call `initial_fetch()` after construction to populate keys.
    pub fn new(url: impl Into<String>, refresh_interval: Duration) -> Self {
        let refresh_interval = refresh_interval.max(MIN_JWKS_REFRESH_INTERVAL);
        Self {
            url: url.into(),
            keys: Arc::new(RwLock::new(HashMap::new())),
            refresh_interval,
        }
    }

    /// Create from environment variables.
    ///
    /// Returns `None` if `JWKS_URL` is not set.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("JWKS_URL").ok()?;
        if url.is_empty() {
            return None;
        }
        let refresh_secs = std::env::var("JWKS_REFRESH_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_JWKS_REFRESH_SECS);

        Some(Self::new(url, Duration::from_secs(refresh_secs)))
    }

    /// Fetch JWKS from the endpoint and populate the key cache.
    pub async fn initial_fetch(&self) -> Result<usize, String> {
        self.refresh_keys().await
    }

    /// Look up a DecodingKey by `kid` (Key ID from JWT header).
    pub async fn get_key(&self, kid: &str) -> Option<DecodingKey> {
        let keys = self.keys.read().await;
        keys.get(kid).cloned()
    }

    /// Number of cached keys.
    pub async fn key_count(&self) -> usize {
        self.keys.read().await.len()
    }

    /// Synchronous read access to cached keys.
    ///
    /// Used by the sync `extract_auth_from_headers` path. If the lock
    /// is held by a writer (during refresh), returns an empty map.
    pub fn keys_blocking(&self) -> std::sync::Arc<HashMap<String, DecodingKey>> {
        // try_read avoids blocking the async runtime
        match self.keys.try_read() {
            Ok(guard) => std::sync::Arc::new(guard.clone()),
            Err(_) => std::sync::Arc::new(HashMap::new()),
        }
    }

    /// Start background refresh task.
    pub fn start_refresh_task(&self) {
        let store = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(store.refresh_interval).await;
                match store.refresh_keys().await {
                    Ok(n) => {
                        tracing::debug!(keys = n, "JWKS refreshed");
                    }
                    Err(e) => {
