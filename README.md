# Qail — Rust PostgreSQL Driver + AST Toolkit

> **Qail is a Rust PostgreSQL toolkit that makes typed AST queries the default for safe, tenant-isolated execution, with optional auto-REST/WebSocket exposure.**

[![Crates.io](https://img.shields.io/badge/crates.io-qail--pg-orange)](https://crates.io/crates/qail-pg)
[![Crates.io](https://img.shields.io/badge/crates.io-qail-orange)](https://crates.io/crates/qail)
[![Docs](https://img.shields.io/badge/docs-qail.rs-blue)](https://qail.rs/docs)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)
[![Version](https://img.shields.io/badge/version-3.1.0-blue)](CHANGELOG.md)
[![Claude for Open Source](https://img.shields.io/badge/supported%20by-Claude%20for%20Open%20Source-d97757)](https://claude.com/contact-sales/claude-for-oss)

---

## Start Here (Driver First)

If you are searching for a **Rust PostgreSQL driver**, start with `qail-pg` + `qail-core`.

```toml
[dependencies]
qail-core = "3.1.0"
qail-pg = "3.1.0"
```

```rust
use qail_core::prelude::*;
use qail_pg::PgDriver;

let mut driver = PgDriver::connect("localhost", 5432, "user", "mydb").await?;
qail_core::rls::init_scope_registries_from_tables(&[("users", "tenant_id")], &[])?;
let ctx = RlsContext::tenant(tenant_id);

let query = Qail::get("users")
    .columns(["id", "email"])
    .eq("active", true)
    .with_rls(&ctx)?;

let rows = driver.fetch_all(&query).await?;
```

## Product Map

| Concept | Crate | Use it for | Primary audience |
|---|---|---|
| AST Kernel | `qail-core` | Typed AST, parser, validator, RLS model, native access policy | Query/model layer |
| Postgres Driver | `qail-pg` | PostgreSQL wire protocol, pooling, pipeline, COPY, LISTEN/NOTIFY | Backend app code |
| Access Gateway | `qail-gateway` | AutoREST, WebSocket, OpenAPI, auth/RLS/policy enforcement | API platform teams |
| SchemaOps CLI | `qail` | Schema pull/diff, phased migrations, codegen, lint | DevEx and CI |
| Flow Engine | `qail-workflow` | Declarative state-machine workflows, waits, retries, side-effect checkpoints | App orchestration |
| Flow Ledger | `qail-workflow-postgres` | PostgreSQL workflow state, leases, idempotency, side-effect replay, timeouts | Durable workflow execution |
| Vector Bridge | `qail-qdrant` | Qdrant vector search and AST-compatible filters | AI/vector workloads |

## Choose Your Mode

1. Driver mode: add `qail-pg` and execute AST queries in your app.
2. Gateway mode: run `qail-gateway` when you want auto-generated REST/WebSocket.
3. Tooling mode: use `qail` CLI for schema and migration workflows.
4. Workflow mode: add `qail-workflow` and optionally `qail-workflow-postgres`
   when app workflows need durable resume, timeout, lease, and side-effect
   replay semantics.

## qail-pg vs tokio-postgres vs sqlx

| Need | `qail-pg` | `tokio-postgres` | `sqlx` |
|---|---|---|---|
| Query API | Typed Qail AST | SQL strings | SQL strings (+ compile-time checked macros) |
| App-side SQL interpolation path | No on AST path | Yes | Yes |
| Tenant scoping model | Built-in RLS context APIs | App-managed | App-managed |
| Auto-REST/WebSocket companion | Yes (`qail-gateway`) | No | No |

Use `qail-pg` when your priority is typed query construction, tenant isolation discipline, and direct wire-level execution from Rust.

## Problem It Solves

Every SaaS backend has the same three recurring failure modes:

1. N+1 query explosions
2. SQL injection from ad-hoc string assembly
3. Tenant data leaks from missing scope filters

Qail addresses these by making AST-first query execution and explicit tenant context the default.

### SQL String vs SQL Bytes (Exact Meaning)

- **SQL string**: query text assembled in app code (manual concatenation/interpolation, dynamic formatting, etc.).
- **SQL bytes**: frontend/backend protocol frames and typed bind-value bytes emitted by the driver.
- **Qail claim**: "no SQL strings" means no **application-level string interpolation path** on the AST flow.
- **PostgreSQL behavior**: PostgreSQL still performs normal parse/plan/execute on received statements (or reuses prepared plans).

### Legacy Syntax Notice

Older pre-1.0 QAIL experiments used symbolic text forms such as `get::users•@id@email@role[active=true][lim=10]` and macro examples such as `qail!("get::users:'id'email [ 'active == true ]")`.

Those forms are historical and are not the canonical `1.x` API surface. Current application code should use the AST/DSL path:

```rust
let query = Qail::get("users")
    .columns(["id", "email", "role"])
    .eq("active", true)
    .limit(10);

let rows = driver.fetch_all(&query).await?;
```

---

## Production Use

Qail is extracted from and hardened against live systems, not built as a demo:

- **[sailtix.com](https://sailtix.com)** — fast-boat booking platform for Indonesia. Search, booking, payments, and multi-tenant operator settlement run on `qail-pg` + `qail-gateway`, with schema lineage managed by the `qail` CLI.
- **[Deck by Qail](https://deck.qail.io)** — operator orders + CRM app on the App Store and Google Play, built on the Qail Gateway auto-REST plane and the Dart SDK.

The RLS model, the N+1 analyzer, and the fail-closed migration engine were each shaped by real incidents in these systems before landing as features.

### Support

Qail's development is supported by Anthropic's [Claude for Open Source](https://claude.com/contact-sales/claude-for-oss) program.

---

## Benchmark: Pattern Cost Under RTT

We benchmarked six execution patterns for the same endpoint objective and canonical payload shape (`id`, `name`, `origin_harbor`, `dest_harbor`) on real PostgreSQL data. The pattern differs (single JOIN vs batched vs N+1), but output is validated as equivalent before timing.

Snapshot runs: **March 25, 2026** (`--release`, `BATTLE_ITERATIONS=200`, warmup `15`, global warmup `15`).

| Network Profile | Qail AST (uncached, 1 query) | Gateway/REST `?expand=` (1 query) | GraphQL + DataLoader (2 queries) | GraphQL naive (N+1, 101 queries) |
|---|---:|---:|---:|---:|
| Loopback (`BATTLE_SIMULATED_RTT_US=0`) | **146.9us** | 164.5us | 146.8us | 4.74ms |
| +250us/query RTT | **475.4us** | 486.4us | 779.4us | 35.1ms |
| +1000us/query RTT | **1237.8us** | 1248.4us | 2287.0us | 111.6ms |

> Main signal: on loopback, single-query and DataLoader are close; once RTT is non-trivial, fewer round trips dominate latency.

<details>
<summary><strong>Methodology notes (click to expand)</strong></summary>

- **Schema used:** current `swb_staging_local` schema (`odyssey_connections` + `harbors`) with a 2×LEFT JOIN shape.
- **Equivalence gate:** benchmark aborts if any approach does not produce the same canonical payload.
- **Cache equalization:** global warmup before timed runs.
