//! Idempotency key middleware.
//!
//! Prevents duplicate mutations (POST, PATCH, DELETE) caused by network retries
//! or client bugs. Clients send `Idempotency-Key: <uuid>` header; the gateway
//! caches the response and replays it on subsequent requests with the same key.
//!
//! - Keys are scoped per principal (`tenant_id + user_id`) to prevent
//!   cross-tenant and cross-user replay.
//! - Cached responses expire after a configurable TTL (default: 24 hours).
//! - Only mutation methods (POST, PATCH, DELETE) are checked; GET/HEAD are ignored.
//! - The store uses an in-memory moka cache with bounded capacity.
//! - Unauthenticated requests bypass idempotency caching to avoid cross-client
//!   key collisions when auth is disabled.

use axum::{
    body::Body,
    http::{
        HeaderMap, Method, Request, StatusCode, Uri,
        header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue},
    },
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use sha2::{Digest, Sha256};

mod middleware;
mod store;
#[cfg(test)]
mod tests;

pub use middleware::idempotency_middleware;
pub use store::IdempotencyStore;
pub(crate) use store::{CachedResponse, lock_in_flight_set};

const MAX_IDEMPOTENCY_KEY_BYTES: usize = 255;

fn json_response(status: StatusCode, body: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// Check if a method is a mutation (eligible for idempotency).
fn is_mutation_method(method: &Method) -> bool {
    matches!(*method, Method::POST | Method::PATCH | Method::DELETE)
}

fn is_transaction_path(uri: &Uri) -> bool {
    let path = uri.path();
    path == "/txn" || path.starts_with("/txn/")
}

/// Extract the `Idempotency-Key` header value.
fn extract_idempotency_key(request: &Request<Body>) -> Result<Option<String>, String> {
    let Some(raw) = request
        .headers()
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
    else {
        return Ok(None);
    };

    let key = raw.trim();
    if key.is_empty() {
        return Ok(None);
    }
    if key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
        return Err(format!(
            "Idempotency-Key exceeds {} byte limit",
            MAX_IDEMPOTENCY_KEY_BYTES
        ));
    }
    if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(
            "Idempotency-Key must use visible ASCII characters without whitespace".to_string(),
        );
    }

    Ok(Some(key.to_string()))
}

fn canonical_query(query: Option<&str>) -> String {
    let Some(raw) = query else {
        return String::new();
    };
    if raw.is_empty() {
        return String::new();
    }

    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    pairs.sort_unstable();
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

fn parse_content_length(headers: &HeaderMap) -> Option<usize> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
}

const IDEMPOTENCY_REPLAY_SAFE_HEADERS: &[&str] = &[
    "location",
    "etag",
    "cache-control",
    "content-location",
    "content-disposition",
];
const IDEMPOTENCY_FINGERPRINT_HEADERS: &[&str] = &[
    "prefer",
    "x-transaction-id",
    "x-branch-id",
    "x-branch",
    "x-qail-result-format",
    "x-impersonate-tenant",
];

fn canonical_fingerprint_headers(headers: &HeaderMap) -> String {
    let mut pairs: Vec<(&str, String)> = IDEMPOTENCY_FINGERPRINT_HEADERS
        .iter()
        .filter_map(|name| {
            headers
                .get(*name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| (*name, v.to_string()))
        })
        .collect();
    pairs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}
