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
