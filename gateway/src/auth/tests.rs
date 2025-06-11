use super::*;
use axum::http::HeaderMap;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};

use super::jwt::detect_jwt_algorithm;

fn platform_admin_claims() -> HashMap<String, serde_json::Value> {
    let mut claims = HashMap::new();
    claims.insert("platform_admin".to_string(), serde_json::Value::Bool(true));
    claims
}

#[test]
fn test_jwt_validation() {
    let secret = "test-secret-key-12345";
    let claims = JwtClaims {
        sub: "user123".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        role: Some("admin".to_string()),
        tenant_id: Some("tenant1".to_string()),
        extra: HashMap::new(),
    };

    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap();

    let config = JwtConfig {
        secret: Some(secret.to_string()),
        algorithm: Algorithm::HS256,
        ..Default::default()
    };

    let auth = validate_jwt(&token, &config).unwrap();
    assert_eq!(auth.user_id, "user123");
    assert_eq!(auth.role, "admin");
    assert_eq!(auth.tenant_id, Some("tenant1".to_string()));
}

#[test]
fn user_id_alias_is_rejected_and_canonical_sub_succeeds() {
    // 2.0: the 1.x engine-style `user_id` alias for `sub` is gone. A signed
    // token that carries ONLY `user_id` must be rejected; the same claims
    // with canonical `sub` must validate.
    let secret = "test-secret-key-12345";
    let exp = (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize;
    let config = JwtConfig {
        secret: Some(secret.to_string()),
        algorithm: Algorithm::HS256,
        ..Default::default()
    };

    let alias_payload = serde_json::json!({
        "user_id": "4fcc89a7-0753-4b8d-8457-71619533dbd8",
        "email": "scootsuperadmin@qail.io",
        "role": "SuperAdmin",
        "exp": exp,
        "iat": exp - 86400,
    });
    let alias_token = encode(
        &Header::default(),
        &alias_payload,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap();
    assert!(
        validate_jwt(&alias_token, &config).is_err(),
        "a signed token with only user_id (no sub) must be rejected in 2.0"
    );

    let sub_payload = serde_json::json!({
        "sub": "4fcc89a7-0753-4b8d-8457-71619533dbd8",
        "email": "scootsuperadmin@qail.io",
        "role": "SuperAdmin",
        "exp": exp,
        "iat": exp - 86400,
    });
    let sub_token = encode(
        &Header::default(),
        &sub_payload,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap();
    let auth = validate_jwt(&sub_token, &config).unwrap();
    assert_eq!(auth.user_id, "4fcc89a7-0753-4b8d-8457-71619533dbd8");
    assert_eq!(auth.role, "SuperAdmin");
    assert_eq!(auth.tenant_id, None);
}

#[test]
fn test_administrator_bypasses_rls() {
    // Platform-level "administrator" role bypasses RLS
    let auth = AuthContext {
        user_id: "master-user".to_string(),
        role: "administrator".to_string(),
        tenant_id: None,
        claims: platform_admin_claims(),
    };
    let rls = auth.to_rls_context();
    assert!(rls.bypasses_rls(), "administrator role should bypass RLS");
}

#[test]
fn test_administrator_pascal_case_bypasses_rls() {
    let auth = AuthContext {
        user_id: "master-user".to_string(),
        role: "Administrator".to_string(),
        tenant_id: None,
        claims: platform_admin_claims(),
    };
    let rls = auth.to_rls_context();
    assert!(
        rls.bypasses_rls(),
        "Administrator (PascalCase) role should bypass RLS"
    );
}
