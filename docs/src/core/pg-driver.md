# PostgreSQL Driver

The `qail-pg` crate provides a **native PostgreSQL driver** with AST-native wire protocol encoding. It communicates directly with Postgres at the wire level — no libpq, no ORM, and no app-side SQL interpolation on the AST path.

## Features

- **AST-Native** — Direct AST to wire protocol on the primary query path
- **Zero-Alloc** — Reusable buffers, no heap allocation per query
- **LRU Statement Cache** — Bounded cache (100 max), auto-evicts
- **SSL/TLS** — Full TLS with mutual TLS (mTLS) support
- **Password Auth Modes** — Supports SCRAM-SHA-256, MD5, and cleartext server flows
- **Enterprise Auth Policy** — Configure allowed auth mechanisms and SCRAM channel binding mode
- **Kerberos/GSS/SSPI Hooks** — Protocol-level support with pluggable token providers (legacy + stateful)
- **Built-in Linux Kerberos Provider** — Optional `enterprise-gssapi` feature for native krb5/GSS flow
- **Protocol Negotiation** — Requests startup protocol 3.2 by default with one-shot fallback to 3.0 on explicit server version rejection
- **Cancel-Key API** — Native bytes cancel-key APIs for protocol 3.0 and 3.2 keys
- **Connection Pooling** — Efficient resource management with RLS-safe checkout
- **COPY Protocol** — Bulk insert for high throughput (1.63M rows/sec)
- **Pipeline Execution** — Multiple queries per round-trip
- **Cursors** — Stream large result sets
- **Transactions** — BEGIN/COMMIT/ROLLBACK

---

## Architecture

Understanding **which type to use** is the most important concept:

```
PgPool (manages N connections, handles checkout/return)
  └── PooledConnection (call `release().await` for deterministic pool return)
        └── PgConnection (raw TCP/TLS stream, wire protocol I/O)
              └── PgDriver (convenience wrapper over PgConnection)
```

| Type | Use When |
|------|----------|
| `PgDriver` | Quick scripts, benchmarks, single-connection use cases |
| `PgConnection` | You need raw control (TLS, mTLS, Unix sockets, manual lifecycle) |
| `PgPool` | **Production code** — multi-connection, concurrent workloads |
| `PooledConnection` | You called `pool.acquire*()` — call `release().await` |

**Rule of thumb:** If you're building a server, use `PgPool`. Everything else is for specialized cases.

---

## Connection Methods

Choose based on your deployment:

| Scenario | Method | Notes |
|----------|--------|-------|
| Local dev (`pg_hba.conf = trust`) | `PgDriver::connect()` | No password required |
| Password auth (most common) | `PgDriver::connect_with_password()` | Auto cleartext / MD5 / SCRAM-SHA-256 |
| Cloud DB (RDS, Cloud SQL, Supabase) | `PgConnection::connect_tls()` | Server-side TLS |
| Zero-trust / mTLS | `PgConnection::connect_mtls()` | Client certificate |
| Enterprise policy (TLS/auth/channel binding) | `PgDriver::connect_with_options()` | Explicit TLS mode + auth controls |
| Unix socket (same host) | `PgConnection::connect_unix()` | Lowest latency |
| `.env` / `DATABASE_URL` | `PgDriver::connect_env()` | Parses URL format |
| Custom config | `PgDriver::builder()` | Builder pattern for full control |

### Basic Connection

```rust
use qail_pg::PgDriver;

// Trust mode (no password)
let driver = PgDriver::connect("localhost", 5432, "user", "db").await?;

// With password (auto-detects MD5 or SCRAM-SHA-256)
let driver = PgDriver::connect_with_password(
    "localhost", 5432, "user", "db", "password"
).await?;

// From DATABASE_URL env var
let driver = PgDriver::connect_env().await?;
```

### SSL/TLS

```rust
use qail_pg::PgConnection;

// Standard TLS — verifies server certificate
let conn = PgConnection::connect_tls("localhost", 5432, "user", "db").await?;
```

### Mutual TLS (Client Certificates)

```rust
use qail_pg::{PgConnection, TlsConfig};

let config = TlsConfig {
    client_cert_pem: cert_bytes,
    client_key_pem: key_bytes,
    ca_cert_pem: Some(ca_bytes),
};

let conn = PgConnection::connect_mtls("localhost", 5432, "user", "db", config).await?;
```

### Enterprise Auth/TLS Policy

```rust
use qail_pg::{AuthSettings, ConnectOptions, PgDriver, ScramChannelBindingMode, TlsMode};

let options = ConnectOptions {
    tls_mode: TlsMode::Require,
    auth: AuthSettings {
        allow_cleartext_password: false,
        allow_md5_password: false,
        allow_scram_sha_256: true,
        channel_binding: ScramChannelBindingMode::Require,
        ..AuthSettings::default()
    },
    ..Default::default()
};

let driver = PgDriver::connect_with_options(
    "db.internal",
    5432,
    "app_user",
    "app_db",
    Some("secret"),
    options,
)
.await?;
```

### Kerberos / GSSAPI Token Hook

QAIL treats Kerberos/GSS/SSPI as an external identity concern. The driver
consumes response tokens through Rust callbacks and enforces the configured
authentication policy; it does not own SSO login, ticket acquisition, or a C
ABI controller for enterprise auth. Use your OS ticket cache, keytab, sidecar,
or enterprise identity stack to obtain credentials, then provide tokens through
`ConnectOptions`.

The provider is stateful (2.0 removed the 1.x function-pointer shape): an
`Arc` closure receiving a `GssTokenRequest` with the mechanism, the server
challenge, and a per-handshake `session_id`.

```rust
use std::sync::Arc;
use qail_pg::{AuthSettings, ConnectOptions, GssTokenRequest, PgDriver};

let provider = Arc::new(move |req: GssTokenRequest<'_>| -> Result<Vec<u8>, String> {
    // req.session_id is stable for one auth handshake.
    // Keep per-session context in your own map if your GSS stack requires it.
    let _ = req;
    Err("wire your stateful provider".to_string())
});

let options = ConnectOptions {
    auth: AuthSettings::gssapi_only(),
    gss_token_provider: Some(provider),
    ..Default::default()
};

let _driver = PgDriver::connect_with_options(
    "db.internal", 5432, "app_user", "app_db", None, options
).await?;
```

### Built-in Linux Kerberos Provider (Feature-Gated)

The built-in Linux provider is a thin adapter over the local Kerberos/GSS
runtime. It validates common environment wiring and uses existing credentials;
it is not an identity broker and does not replace enterprise SSO tooling.

```rust
#[cfg(all(feature = "enterprise-gssapi", target_os = "linux"))]
{
    use qail_pg::{
        AuthSettings, ConnectOptions, LinuxKrb5ProviderConfig, PgDriver,
        linux_krb5_preflight, linux_krb5_token_provider,
    };

    let gss_cfg = LinuxKrb5ProviderConfig {
        service: "postgres".to_string(),
        host: "db.internal".to_string(),
        target_name: None, // optional override, e.g. Some("postgres@db.internal".into())
    };

    let report = linux_krb5_preflight(&gss_cfg)?;
    for warning in &report.warnings {
        eprintln!("Kerberos preflight warning: {}", warning);
    }

    let provider = linux_krb5_token_provider(gss_cfg)?;

    let options = ConnectOptions {
        auth: AuthSettings::gssapi_only(),
        gss_token_provider: Some(provider),
        ..Default::default()
    };

    let _driver = PgDriver::connect_with_options(
        "db.internal", 5432, "app_user", "app_db", None, options
    ).await?;
}
```

### Unix Socket

```rust
let conn = PgConnection::connect_unix(
    "/var/run/postgresql",  // socket directory
    "user",
    "db"
).await?;
```

---

## AST-Native Queries

All queries are constructed through the typed AST — no raw SQL strings.

```rust
use qail_core::Qail;

let cmd = Qail::get("users").select_all().limit(10);

// Fetch all rows
let rows = driver.fetch_all(&cmd).await?;

// Fetch one row
let row = driver.fetch_one(&cmd).await?;

// Execute mutation (returns affected rows)
let affected = driver.execute(&cmd).await?;
```

---

## Statement Cache (LRU)

Prepared statements are cached automatically. The AST is hashed by structure, so identical query shapes reuse the same prepared statement.

Cached execution includes one-shot self-heal for common server-side invalidation cases
(`prepared statement does not exist`, `cached plan must be replanned`): local cache state is
cleared and the statement is retried once automatically.

```rust
// Cache is bounded (default: 100 statements)
// Auto-evicts least recently used when full

let (size, capacity) = driver.cache_stats();  // (42, 100)

// Manual clear if needed
driver.clear_cache();
```

| Method | Description |
|--------|-------------|
| `fetch_all()` | Uses cache (~25,000 q/s) |
| `fetch_all_with_format(cmd, ResultFormat::Binary)` | Cached fetch with binary column format |
| `fetch_all_uncached()` | Skips cache |
| `fetch_all_uncached_with_format(...)` | Uncached fetch with text/binary result format |
| `cache_stats()` | Returns (current, max) |
| `clear_cache()` | Frees all cached statements |

---

## Pipeline Methods

Pipelining sends multiple queries in a **single network round-trip**. This is the key to high throughput. Choose based on your needs:

```
Do you need return values from each query?
├── Yes
│   └── pipeline_ast()              — full parse/bind/execute per query, returns rows
│
└── No (fire-and-forget mutations)
    ├── Repeating the same query shape with different params?
    │   ├── pipeline_ast_cached()   — hash-based statement reuse
    │   └── pipeline_prepared_fast()— named prepared statement reuse
    │
    └── Different query shapes?
        ├── pipeline_ast_fast()     — parse+bind+execute, discard results
        ├── pipeline_simple_fast()  — simple query protocol (no params)
        └── pipeline_bytes_fast()   — pre-encoded buffers (fastest possible)
```

### Quick Reference

| Method | Returns Rows? | Statement Caching | Relative Speed |
|--------|:---:|:---:|:---:|
| `pipeline_ast()` | ✅ | Hash-based | ★★★ |
| `pipeline_ast_fast()` | ❌ | None | ★★★★ |
| `pipeline_ast_cached()` | ❌ | Hash + LRU | ★★★★★ |
| `pipeline_bytes_fast()` | ❌ | Pre-encoded | ★★★★★ |
| `pipeline_prepared_fast()` | ❌ | Named | ★★★★★ |
| `pipeline_prepared_zerocopy()` | ❌ | Named + zero-copy | ★★★★★ |
| `pipeline_prepared_ultra()` | ❌ | Named + ultra | ★★★★★+ |

