# Security Audit Report — QAIL as Hasura Replacement

**Date:** 2025-02-12  
**Scope:** Gateway, auth, policy engine, REST API, FFI encoder, multi-tenancy

---

## Executive Summary

QAIL has strong foundations: AST-native SQL (no injection), RLS integration, policy engine with SQL escaping, rate limiting, and body size limits. Several issues should be addressed before production deployment as a Hasura replacement.

**Critical:** 1  
**High:** 2  
**Medium:** 4  
**Low:** 3  

---

## Critical Findings

### C1. Webhook Auth Bypass — Complete Authentication Bypass

**File:** `gateway/src/auth.rs:270-295`

**Issue:** `try_webhook_auth()` never calls the webhook URL. It only reads `x-webhook-user-id`, `x-webhook-role`, and `x-webhook-tenant-id` from the incoming request headers.

```rust
fn try_webhook_auth(headers: &HeaderMap, _webhook_url: &str) -> Option<AuthContext> {
    // _webhook_url is UNUSED
    let user_id = headers.get("x-webhook-user-id").and_then(|v| v.to_str().ok())?;
    let role = headers.get("x-webhook-role")...
    let tenant_id = headers.get("x-webhook-tenant-id")...
```

**Impact:** With `WEBHOOK_AUTH_URL` set, any client can send spoofed headers and authenticate as any user/tenant.

**Remediation:**
- **Option A:** Implement real webhook verification: HTTP POST to the webhook with request headers, parse response body (or response headers) for auth context.
- **Option B:** Disable webhook auth when the gateway is not behind a trusted proxy that performs the webhook call and sets these headers. Add a config flag `webhook_auth_trust_proxy_only`.
- **Option C:** Remove webhook auth until it is fully implemented.

---

## High Findings

### H1. Policy `$tenant_id` Placeholder Not Supported

**File:** `gateway/src/policy.rs:167-185`

**Issue:** `expand_filter()` replaces `$user_id`, `$role`, and keys from `auth.claims`, but **not** `$tenant_id`. Example policies use `filter: "tenant_id = $tenant_id"`, which stays literal and does not scope by tenant.

```rust
fn expand_filter(&self, template: &str, auth: &AuthContext) -> String {
    result = result.replace("$user_id", ...);
    result = result.replace("$role", ...);
    for (key, value) in &auth.claims { ... }  // tenant_id not in claims
    // $tenant_id is never replaced!
}
```

**Impact:** Tenant isolation policies that rely on `$tenant_id` do not work. RLS at the DB layer may still apply if `auth.to_rls_context()` sets operator_id, but gateway-level policy filters will be incorrect.

**Remediation:** Add `$tenant_id` expansion in `expand_filter()`:
```rust
if let Some(ref tid) = auth.tenant_id {
    result = result.replace("$tenant_id", &format!("'{}'", tid.replace('\'', "''")));
}
```

---

### H2. Sensitive Data in Logs

**File:** `gateway/src/handler.rs:107`

**Issue:** Full query text is logged at `info` level:
```rust
tracing::info!("Executing text query: {} (user: {})", query_text, auth.user_id);
```

**Impact:** PII, secrets, or PHI in queries will appear in logs and log aggregation.

**Remediation:**
- Log at `debug` or `trace` only.
- Optionally hash/summarize queries for audit (e.g., table + action).
- Ensure log retention and access controls meet compliance.

---

## Medium Findings

### M1. CORS Defaults to Allow All Origins

**File:** `gateway/src/router.rs:112-114`

**Issue:** When `cors_allowed_origins` is empty, `allow_origin(Any)` is used.

**Impact:** Any origin can make credentialed requests if the frontend sends cookies/credentials. Increases risk of CSRF or confused deputy if credentials are used.

**Remediation:** For production, require explicit origins. Consider changing default to deny when `cors_allowed_origins` is empty, or document that production must set this.

---

### M2. Dev Mode Auth Can Be Enabled in Production

**File:** `gateway/src/auth.rs:234-239`

**Issue:** `QAIL_DEV_MODE=true` enables header-based auth (`x-user-id`, `x-role`, `x-tenant-id`) without JWT. If this env var is set in production, anyone can spoof identity.

**Remediation:**
- Add a startup check that fails if `QAIL_DEV_MODE` is set and `JWT_SECRET` is unset.
- Or bind dev mode to `RUST_LOG` / a separate `NODE_ENV`-style variable.

---

