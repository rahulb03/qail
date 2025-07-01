# Auth Cookbook — Qail Gateway

How authentication flows from HTTP request to Row-Level Security (RLS) isolation.

---

## Architecture

```
Client Request
    │  Authorization: Bearer <jwt>
    ▼
┌─────────────────────────────────────┐
│  extract_auth_from_headers()        │
│  → JwtClaims { sub, role,           │
│    tenant_id, extra }               │
│  → AuthContext { user_id, role,     │
│    tenant_id, claims }              │
└──────────────┬──────────────────────┘
               │
               ▼  (if tenant_id missing)
┌─────────────────────────────────────┐
│  enrich_with_operator_map()         │
│  user_id → tenant_id lookup         │
│  (cache loaded at startup)          │
└──────────────┬──────────────────────┘
               │
               ▼
┌─────────────────────────────────────┐
│  to_rls_context()                   │
│  → RlsContext { tenant_id,          │
│    user_id, is_super_admin }        │
└──────────────┬──────────────────────┘
               │
               ▼
┌─────────────────────────────────────┐
│  fetch_all_with_rls(cmd, rls_sql)   │
│  Pipelined: BEGIN + set_config()    │
│  + query in single roundtrip        │
└─────────────────────────────────────┘
```

---

## 1. JWT Authentication (Production)

Set one env var:

```bash
JWT_SECRET=your-256-bit-secret
```

### JWT Payload Format

**Standard JWT:**
```json
{
  "sub": "user-uuid-123",
  "role": "admin",
  "tenant_id": "operator-uuid-456",
  "exp": 1739000000
}
```

**Engine-style JWT** (also supported):
```json
{
  "user_id": "user-uuid-123",
  "role": "SuperAdmin",
  "tenant_id": "tenant-uuid-456",
  "exp": 1739000000
}
```

Both `sub` and `user_id` are accepted for the authenticated user. Tenant scope must be carried by `tenant_id` or resolved from the startup user→tenant cache; legacy `operator_id` claims are retained in `extra` but are not promoted into tenant scope.

### Supported Algorithms

| Env Var | Algorithm | Key Type |
|---------|-----------|----------|
| `JWT_SECRET` | HS256 (default) | Shared secret |
| `JWT_PUBLIC_KEY` | RS256/RS384/RS512 | RSA public key (PEM) |

### Request Format

```bash
curl -X POST http://localhost:8080/qail \
  -H "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9..." \
  -d 'get orders fields id, total, status limit 10'
```

---

## 2. Header-Based Auth (Development Only)

For local development without JWT infrastructure:

```bash
QAIL_DEV_MODE=true
```

```bash
curl -X POST http://localhost:8080/qail \
  -H "X-User-ID: user-123" \
  -H "X-User-Role: admin" \
  -H "X-Tenant-ID: operator-456" \
  -d 'get orders fields id, total limit 10'
