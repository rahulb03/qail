use super::*;
use axum::http::HeaderMap;
use std::time::Duration;

#[test]
fn store_insert_and_get() {
    let store = IdempotencyStore::new(100, Duration::from_secs(60));

    store.insert(
        "op-1",
        "key-abc",
        CachedResponse {
            status: 201,
            body: b"created".to_vec(),
            content_type: "application/json".to_string(),
            replay_headers: vec![],
            request_fingerprint: "POST:/test".to_string(),
        },
    );

    let cached = store.get("op-1", "key-abc").unwrap();
    assert_eq!(cached.status, 201);
    assert_eq!(cached.body, b"created");
    assert_eq!(cached.content_type, "application/json");

    assert!(store.get("op-1", "nonexistent").is_none());
}

#[test]
fn store_scoped_by_tenant() {
    let store = IdempotencyStore::new(100, Duration::from_secs(60));

    store.insert(
        "op-1",
        "key-same",
        CachedResponse {
            status: 201,
            body: b"op1-response".to_vec(),
            content_type: "application/json".to_string(),
            replay_headers: vec![],
            request_fingerprint: "POST:/test".to_string(),
        },
    );

    assert!(store.get("op-2", "key-same").is_none());
    assert!(store.get("op-1", "key-same").is_some());
}

#[test]
fn store_cache_key_is_not_colon_ambiguous() {
    let store = IdempotencyStore::new(100, Duration::from_secs(60));

    store.insert(
        "tenant:user",
        "abc",
        CachedResponse {
            status: 201,
            body: b"tenant-user-response".to_vec(),
            content_type: "application/json".to_string(),
            replay_headers: vec![],
            request_fingerprint: "POST:/test".to_string(),
        },
    );

    assert_ne!(
        IdempotencyStore::cache_key("tenant:user", "abc"),
        IdempotencyStore::cache_key("tenant", "user:abc")
    );
    assert!(
        store.get("tenant", "user:abc").is_none(),
        "colon-bearing scope/key components must not collide"
    );
}

#[test]
fn idempotency_scope_includes_tenant_and_user() {
    let auth = crate::auth::AuthContext {
        user_id: "user-1".to_string(),
        role: "operator".to_string(),
        tenant_id: Some("tenant-a".to_string()),
        claims: std::collections::HashMap::new(),
    };
    assert_eq!(idempotency_scope_from_auth(&auth), "tenant-a:user-1");
}

#[test]
fn idempotency_scope_keeps_users_isolated_without_tenant() {
    let auth_a = crate::auth::AuthContext {
        user_id: "user-a".to_string(),
        role: "user".to_string(),
        tenant_id: None,
        claims: std::collections::HashMap::new(),
    };
    let auth_b = crate::auth::AuthContext {
        user_id: "user-b".to_string(),
        role: "user".to_string(),
        tenant_id: None,
        claims: std::collections::HashMap::new(),
    };
    assert_eq!(idempotency_scope_from_auth(&auth_a), "_:user-a");
    assert_eq!(idempotency_scope_from_auth(&auth_b), "_:user-b");
}

#[test]
fn idempotency_scope_for_anonymous_is_shared_literal() {
    let auth = crate::auth::AuthContext::anonymous();
    assert_eq!(idempotency_scope_from_auth(&auth), "anonymous");
}

#[test]
fn store_different_keys_independent() {
    let store = IdempotencyStore::new(100, Duration::from_secs(60));

    store.insert(
        "op-1",
        "key-a",
        CachedResponse {
            status: 201,
            body: b"a".to_vec(),
            content_type: "application/json".to_string(),
            replay_headers: vec![],
            request_fingerprint: "POST:/test".to_string(),
        },
    );
    store.insert(
        "op-1",
        "key-b",
        CachedResponse {
            status: 200,
            body: b"b".to_vec(),
            content_type: "application/json".to_string(),
            replay_headers: vec![],
            request_fingerprint: "POST:/test".to_string(),
        },
    );

    let a = store.get("op-1", "key-a").unwrap();
    let b = store.get("op-1", "key-b").unwrap();
    assert_eq!(a.status, 201);
    assert_eq!(b.status, 200);
}

#[test]
fn is_mutation_method_check() {
    assert!(is_mutation_method(&Method::POST));
    assert!(is_mutation_method(&Method::PATCH));
    assert!(is_mutation_method(&Method::DELETE));
    assert!(!is_mutation_method(&Method::GET));
    assert!(!is_mutation_method(&Method::HEAD));
    assert!(!is_mutation_method(&Method::OPTIONS));
    assert!(!is_mutation_method(&Method::PUT));
}

#[test]
fn transaction_paths_bypass_idempotency() {
    for path in [
        "/txn",
        "/txn/begin",
        "/txn/query",
        "/txn/commit?trace=1",
        "/txn/rollback",
        "/txn/savepoint",
    ] {
        let uri = path.parse::<Uri>().expect("valid transaction uri");
        assert!(is_transaction_path(&uri), "{path} should bypass");
    }

    for path in ["/txns/begin", "/api/txn/begin", "/transaction/begin"] {
        let uri = path.parse::<Uri>().expect("valid non-transaction uri");
        assert!(!is_transaction_path(&uri), "{path} should not bypass");
    }
}

#[test]
fn extract_idempotency_key_from_header() {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/test")
        .header("idempotency-key", "abc-123")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        extract_idempotency_key(&req).unwrap(),
        Some("abc-123".to_string())
    );

    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/test")
        .body(Body::empty())
        .unwrap();
    assert_eq!(extract_idempotency_key(&req2).unwrap(), None);

    let req3 = Request::builder()
        .method(Method::POST)
        .uri("/test")
        .header("idempotency-key", "  ")
        .body(Body::empty())
        .unwrap();
    assert_eq!(extract_idempotency_key(&req3).unwrap(), None);
}

#[test]
fn extract_idempotency_key_rejects_invalid_keys() {
    let long_key = "a".repeat(256);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/test")
