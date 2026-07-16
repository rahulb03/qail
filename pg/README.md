# qail-pg

**QAIL Postgres Driver** - typed AST queries executed through the native
PostgreSQL wire protocol.

[![Crates.io](https://img.shields.io/crates/v/qail-pg.svg)](https://crates.io/crates/qail-pg)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](https://opensource.org/licenses/Apache-2.0)

A high-performance async PostgreSQL driver that speaks the wire protocol
directly. `qail-pg` is the driver layer of QAIL and is intended for backend
code that wants AST-first query construction instead of SQL-string-centric app
code.

## Positioning

qail-pg is a **Rust PostgreSQL driver** for teams that want:

- a typed AST query surface instead of SQL-string-centric app code
- explicit tenant-scoping APIs on query objects
- direct wire-protocol execution with pipelining and COPY support
- prepared AST execution, pooling, LISTEN/NOTIFY, COPY, replication helpers,
  and production protocol failure handling

## Quick Comparison

| Need | `qail-pg` | `tokio-postgres` | `sqlx` |
|---|---|---|---|
| Primary query API | Typed Qail AST | SQL strings | SQL strings (+ checked macros) |
| App-side SQL interpolation path | No on AST path | Yes | Yes |
| Built-in tenant context model | Yes (`RlsContext`) | App-managed | App-managed |
| Auto-REST companion | Yes (`qail-gateway`) | No | No |

## SQL String vs SQL Bytes

- **SQL string**: text query built in app code (format/concat/interpolate).
- **SQL bytes**: PostgreSQL frontend/backend protocol bytes (`Parse`, `Bind`, `Execute`, result frames) and encoded bind values.
- **What qail-pg does**: compiles QAIL AST into protocol messages and typed values.
- **What PostgreSQL still does**: server-side parse/plan/execute is still normal PostgreSQL behavior.

## Legacy Syntax Notice

You may still find pre-1.0 search results showing symbolic QAIL strings like `get::users•@id@email@role[active=true][lim=10]` or old macro examples like `qail!("get::users:'id'email [ 'active == true ]")`.

Those are historical docs from older releases. `qail-pg 1.3.x` is documented
and optimized around the native AST path:

```rust
let query = Qail::get("users")
    .columns(["id", "email", "role"])
    .eq("active", true)
    .limit(10);

let rows = driver.fetch_all(&query).await?;
```

## Inspect Real Wire Bytes

Run the built-in demo:

```bash
cargo run -p qail-pg --example wire_bytes_demo
```

For:

```rust
Qail::get("users")
    .select_all()
    .filter("active", Eq, true)
```

you will see:

- SQL view: `SELECT * FROM users WHERE active = $1`
- bind param `$1`: `74` (`'t'` for boolean true)
- wire frames: `Parse (P) + Bind (B) + Describe (D) + Execute (E) + Sync (S)`

This shows the exact protocol-byte path used by the driver.

## Features

- **AST-Native** - Compiles QAIL AST directly to PostgreSQL wire protocol
- **Query Pipelining** - batch operations via `pipeline_execute_count()`
- **SSL/TLS** - Production-ready with `tokio-rustls`
- **Password Auth Modes** - Supports SCRAM-SHA-256, MD5, and cleartext server flows
- **Protocol 3.2 Ready** - Requests startup protocol 3.2 by default with one-shot fallback to 3.0 on explicit protocol rejection
- **Cancel-Key Support** - Variable-length cancel keys via bytes-native APIs (`CancelToken::cancel_query`, `get_cancel_key_bytes`)
- **Connection Pooling** - Built-in `PgPool`
- **Transactions** - Full `begin`/`commit`/`rollback` support
- **Enterprise Auth Hooks** - optional GSS/Kerberos token-provider integration
  without moving C/FFI auth control into the Rust core

## Installation

```toml
[dependencies]
qail-pg = "3.1.0"
qail-core = "3.1.0"
```

The primary runtime path is AST-native. Use `Qail::get/add/set/del`,
expression builders, and typed bind values instead of formatting SQL strings in
application code.

## Quick Start

```rust
use qail_core::prelude::*;
use qail_pg::PgDriver;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut driver = PgDriver::connect_with_password(
        "localhost", 5432, "postgres", "mydb", "password"
    ).await?;

    let tenant_id = "018f6a60-4d5f-7a9d-9f4c-7dd8c338f1d2";
    let ctx = RlsContext::tenant(tenant_id);

    let cmd = Qail::get("users")
        .columns(["id", "name", "email"])
        .eq("active", true)
