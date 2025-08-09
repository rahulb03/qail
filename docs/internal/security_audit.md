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

### M3. FFI Encoder — Missing Null Checks on Some Pointers

**File:** `encoder/src/lib.rs`

**Issue:** Some FFI functions use `CStr::from_ptr` after a null check, but others do not. Examples:
- `qail_encode_parse`: `sql` is checked, but if `name` is null it is handled; when `name` is non-null, `CStr::from_ptr(name)` is used correctly.
- `qail_encode_bind_execute_batch`: `params.add(i)` may yield invalid pointers if `params` is non-null but points to an undersized array.

**Impact:** Undefined behavior if C callers pass invalid pointers (e.g., truncated arrays).

**Remediation:** Add explicit null checks before all `from_ptr`/deref. Validate array bounds for `params` and `params_count` before indexing.

---

### M4. `/api/_schema` and `/metrics` Lack Auth

**Files:** `gateway/src/rest.rs`, `gateway/src/metrics.rs`

**Issue:** `/api/_schema` (schema introspection) and `/metrics` (Prometheus) are unauthenticated. Schema exposure can reveal table/column structure; metrics can expose internal behavior.

**Remediation:**
- Protect with API key, mTLS, or network isolation (e.g., Prometheus scraping from trusted network only).
- Or add config: `schema_endpoint_public: false`, `metrics_endpoint_public: false` with auth when disabled.

---

## Low Findings

### L1. Document Webhook Auth Proxy Requirement

**File:** `docs/src/gateway/auth.md`

**Issue:** Docs say “The gateway forwards the specified headers to your auth endpoint,” but the implementation does not call the webhook. If the design is “trust proxy headers,” this must be clearly documented.

**Remediation:** Update docs to state that webhook auth **requires** a trusted reverse proxy that performs the webhook call and sets `x-webhook-*` headers. Warn that direct exposure with `WEBHOOK_AUTH_URL` allows header spoofing.

---

### L2. `qail_response_get_string` Returns Dangling Pointer Documentation

**File:** `encoder/src/lib.rs:679-681`

**Issue:** The returned pointer is valid only until the response is freed. Callers can easily use it after `qail_response_free()`.

**Remediation:** Document clearly and consider returning owned data (e.g., copy into caller buffer) or a different lifecycle model.

---

---

## What’s Solid

| Area | Status |
|------|--------|
| SQL injection | AST-native; values are parameterized or escaped |
| Policy filter injection | `expand_filter` escapes `$user_id`, `$role`, claims |
| RLS and tenant isolation | `acquire_raw` restricted; RLS context set before queries |
| Rate limiting | Token bucket, IP-based, max bucket cap |
| Body size | 2 MiB limit |
| Security headers | X-Content-Type-Options, X-Frame-Options, Referrer-Policy |
| Query cost checks | EXPLAIN pre-check with cost/row limits |
| Connection reuse | DISCARD ALL + RLS reset between tenants |
| Super admin abuse | JWT `is_super_admin` claim ignored; only role used |

---

## Hasura Comparison Checklist

| Feature | QAIL | Notes |
|--------|------|-------|
| JWT auth | Yes | HS256/RS256 |
| Permissions per role/table | Yes | YAML policy engine |
| RLS integration | Yes | PostgreSQL session vars |
| SQL injection resistance | Yes | AST-based |
| Rate limiting | Yes | Per-IP |
| CORS | Configurable | Default allows all — tighten for prod |
| Schema introspection | Yes | `/api/_schema` — consider protecting |
| Webhook auth | Broken | Fix or disable |
| Tenant isolation | Yes | RLS + policy filters |

---

---

## Extended Audit (Phase 2)

### E1. Cache Key Missing `tenant_id` — Cross-Tenant Cache Poisoning (High)

**Files:** `gateway/src/handler.rs:219`, `gateway/src/rest.rs:568`

**Issue:** Cache keys use `user_id` but not `tenant_id`:
- `/qail` handler: `format!("{}:{}", auth.user_id, shape_cache_key(cmd))`
- REST handler: `format!("rest:{}:{}:{}", table_name, auth.user_id, request.uri())`

When the same user has access to multiple tenants (e.g. one person managing several orgs), their `user_id` is identical across tenants. Tenant A runs `GET orders` → cached. Tenant B (same user, different tenant) runs `GET orders` → cache HIT → receives Tenant A's data.

**Remediation:** Include `tenant_id` (or `operator_id`) in all cache keys:
```rust
let tenant = auth.tenant_id.as_deref().unwrap_or("anon");
let cache_key = format!("{}:{}:{}", tenant, auth.user_id, shape_cache_key(cmd));
```

---

### E2. Batch Endpoint — No Query Count Limit (Medium)

**File:** `gateway/src/handler.rs:356-370`

**Issue:** `execute_batch` accepts `Vec<String>` with no upper bound. An attacker can send thousands of queries in one request, exhausting DB connections or CPU.

**Remediation:** Add `max_batch_queries` config (default 50–100), reject with 413 if exceeded.

---

### E3. Bincode Deserialization — Allocation Bombs (Medium)
