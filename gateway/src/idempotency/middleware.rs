use super::*;
use axum::middleware::Next;
use std::sync::Arc;

const IDEMPOTENCY_RESPONSE_TOO_LARGE_BODY: &str = r#"{"error":"idempotency_response_too_large","message":"Mutation completed but response exceeded the idempotency replay buffer. Retrying with the same idempotency key will replay this error without re-executing the mutation."}"#;

/// RAII guard that removes an in-flight key when dropped.
/// Ensures cleanup even on panic or tokio task cancellation.
struct InFlightGuard {
    store_in_flight: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    key: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        lock_in_flight_set(&self.store_in_flight).remove(&self.key);
    }
}

/// Idempotency middleware — intercepts mutation requests with `Idempotency-Key` header.
///
/// Flow:
/// 1. GET/HEAD → pass through immediately.
/// 2. No `Idempotency-Key` header → pass through immediately.
/// 3. Key found in cache → return cached response (replay).
/// 4. Key not in cache → execute handler, cache response, return.
pub async fn idempotency_middleware(
    axum::extract::State(state): axum::extract::State<Arc<crate::GatewayState>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if !is_mutation_method(request.method()) {
        return next.run(request).await;
    }

    if is_transaction_path(request.uri()) {
        return next.run(request).await;
    }

    let idempotency_key = match extract_idempotency_key(&request) {
        Ok(Some(key)) => key,
        Ok(None) => return next.run(request).await,
        Err(message) => {
            return crate::middleware::ApiError::bad_request("INVALID_IDEMPOTENCY_KEY", message)
                .into_response();
        }
    };

    let auth = crate::auth::extract_auth_for_state(request.headers(), state.as_ref()).await;
    let idempotency_scope = idempotency_scope_from_auth(&auth);
    if idempotency_scope == "anonymous" {
        // SECURITY: avoid cross-client idempotency key collisions when auth is disabled.
        return next.run(request).await;
    }
    let auth_fingerprint = auth_replay_fingerprint(&auth);
    let body_limit = state.config.max_request_body_bytes;

    let (parts_req, body_req) = request.into_parts();
    let body_bytes_req = match axum::body::to_bytes(body_req, body_limit).await {
        Ok(b) => b,
        Err(_) => {
            return json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                r#"{"error":"payload_too_large","message":"Request body exceeds configured limit for idempotent mutations"}"#,
            );
        }
    };
    let request_fingerprint = request_fingerprint_with_auth(
        &parts_req.method,
        &parts_req.uri,
        &parts_req.headers,
        parts_req
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        &body_bytes_req,
        &auth_fingerprint,
    );
    let request = Request::from_parts(parts_req, Body::from(body_bytes_req));

    if let Some(cached) = state
        .idempotency_store
        .get(&idempotency_scope, &idempotency_key)
    {
        if cached.request_fingerprint != request_fingerprint {
            tracing::warn!(
                idempotency_scope = %idempotency_scope,
                idempotency_key = %idempotency_key,
                stored = %cached.request_fingerprint,
                current = %request_fingerprint,
                "Idempotency key fingerprint mismatch — key reuse across routes"
            );
            return json_response(
                StatusCode::CONFLICT,
                r#"{"error":"idempotency_key_conflict","message":"This idempotency key was already used for a different request fingerprint. Use a new key."}"#,
            );
        }

        tracing::info!(
            idempotency_scope = %idempotency_scope,
            idempotency_key = %idempotency_key,
            "Idempotency key hit — replaying cached response"
        );
        crate::metrics::record_idempotency_hit();
        return build_response_from_cache(cached);
    }

    let cache_key = IdempotencyStore::cache_key(&idempotency_scope, &idempotency_key);
