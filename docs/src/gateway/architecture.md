# Architecture & Invariants

This page describes the gateway's internal architecture — the request lifecycle, security boundaries, and the invariants that make multi-tenant isolation structural rather than behavioral.

**Read time: ~10 minutes.**

Recent hardening:
- Policy evaluation now avoids premature deny outcomes when later matching policies allow the operation.
- Handler execution paths consistently run command optimization before DB execution.
- Native access policy now covers operation and column checks across gateway execution paths.

---

## Request Lifecycle

Every HTTP request flows through a fixed, ordered pipeline:

```
 Client Request
       │
 ┌─────▼─────────────────────────────────────────────────────┐
 │  1. CORS + Security Headers                               │
 │     X-Content-Type-Options: nosniff                       │
 │     X-Frame-Options: DENY                                 │
 │     Body size limit: 2 MiB                                │
 ├───────────────────────────────────────────────────────────┤
 │  2. Rate Limiter                                          │
 │     Token bucket per IP (configurable burst + rate)       │
 │     → 429 Too Many Requests on exhaustion                 │
 ├───────────────────────────────────────────────────────────┤
 │  3. Authentication                                        │
 │     JWT validation (HS256) -> extract tenant_id,           │
 │     user_id, role/scope claims                            │
 │     Dev headers only when QAIL_DEV_MODE=true              │
 ├───────────────────────────────────────────────────────────┤
 │  4. Policy Checks                                         │
 │     Native TOML/JSON access policy for operation/columns  │
 │     Legacy gateway policy compatibility when configured   │
 │     → 403 Forbidden on policy violation                   │
 ├───────────────────────────────────────────────────────────┤
 │  5. Tenant Concurrency Gate                               │
 │     Per-tenant semaphore (configurable permits)           │
 │     Prevents one tenant from consuming all connections    │
 │     → 429 on tenant saturation                            │
 ├───────────────────────────────────────────────────────────┤
 │  6. Connection Acquisition                                │
 │     pool.acquire_with_rls(RlsContext) or                  │
 │     pool.acquire_with_rls_timeout(RlsContext, timeout)    │
 │     Sets PostgreSQL GUCs:                                 │
 │       set_config('app.current_tenant_id', '...', true)    │
 │       set_config('app.current_user_id', '...', true)      │
 │       set_config('app.is_super_admin', '...', true)       │
 ├───────────────────────────────────────────────────────────┤
 │  7. EXPLAIN Pre-Check (reads only)                        │
 │     EXPLAIN on generated SQL before execution             │
 │     Rejects if cost > explain_max_cost                    │
 │              or rows > explain_max_rows                   │
 │     → QUERY_TOO_EXPENSIVE with structured JSON detail     │
 ├───────────────────────────────────────────────────────────┤
 │  8. Query Execution                                       │
 │     AST → SQL transpilation → prepared statement cache    │
 │     PostgreSQL RLS policies filter rows invisibly         │
 │     Result row cap: max_result_rows (configurable)        │
 ├───────────────────────────────────────────────────────────┤
 │  9. Connection Release                                    │
 │     COMMIT → resets txn-local RLS + statement_timeout      │
 │     Prepared statement caches remain hot for reuse         │
 │     Connection returned to pool in clean state            │
 └───────────────────────────────────────────────────────────┘
       │
 JSON Response + X-Request-Id + X-Response-Time
```

---

## Connection Safety Model

The connection pool enforces a strict lifecycle:

### Acquisition

Four public methods:

| Method | RLS | Timeout | Use Case |
|--------|-----|---------|----------|
| `acquire_with_rls(ctx)` | ✅ Set | Default | Normal tenant queries |
| `acquire_with_rls_timeout(ctx, ms)` | ✅ Set | Custom | Gateway with `statement_timeout_ms` |
| `acquire_system()` | ✅ Empty | Default | Schema introspection, migrations |
| `acquire_raw()` ⚠️ | ❌ None | Default | Advanced/internal paths that set RLS immediately |

### Release

Every connection release executes:

```sql
COMMIT;   -- Ends txn opened by RLS setup; resets transaction-local GUCs
```

With transaction-local settings (`set_config(..., true)` + `SET LOCAL`), this resets:
- RLS context GUCs
