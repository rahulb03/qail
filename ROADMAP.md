# QAIL Roadmap 2026: The Provably Correct Backend

> *"If it compiles, the query is correct."*

---

## Current Priorities (March 2026)

1. Wire-protocol hardening and panic-path elimination in hot decode/IO paths.
2. Validator/syn unification and stronger cross-file N+1 + schema drift detection.
3. Migration safety defaults (destructive-change opt-ins, shadow receipts, lock-risk gates).
4. Enterprise PostgreSQL auth/protocol parity planning (SCM, SSPI, SCRAM channel-binding correctness).

The sections below are a historical milestone log of completed and deferred roadmap phases.

---

## Enterprise PostgreSQL Parity (Planned)

- [x] v0.24.6 compatibility baseline:
  - Decode PostgreSQL auth code `6` (`AuthenticationSCMCredential`) explicitly.
  - Add libpq URL aliases (`krbsrvname`, `gsshostname`, `gsslib`) in parser.
- [ ] True SCM credential auth implementation (Unix ancillary credential passing).
- [ ] Native SSPI provider implementation (Windows-first deep integration).
- [ ] Full RFC-accurate `tls-server-end-point` hash algorithm selection for SCRAM channel binding.

---

## 1. First-Class Relations ✅

### Phase 1: Runtime Registry ✅ (v0.15.0)
- [x] `ref:` syntax in `schema.qail`
- [x] `RelationRegistry` for runtime lookup
- [x] `Qail::join_on("table")` — string-based API

### Phase 2: Fully Typed Codegen ✅ (v0.16.0)
- [x] `build.rs` generates `schema_gen.rs` with typed structs
- [x] Table structs implement `Table` trait
- [x] `TypedColumn<T>` with Rust type mapping (SQL→Rust: uuid→Uuid, text→String, etc.)
- [x] `Qail::get()` accepts typed table markers via `AsRef<str>`
- [x] `typed_column()` accepts `TypedColumn<T>` in `builders/typed.rs`

### Phase 3: Logic-Safe Relations ✅ (v0.16.0)
- [x] `RelatedTo<T>` trait in `typed.rs`
- [x] Codegen generates bidirectional `RelatedTo` impls from `ref:` annotations
- [x] `TypedQail<T>` wrapper + `join_related()` with trait bound
- [x] Compile error if joining unrelated tables

### Phase 4: Compile-Time Data Governance ✅ (v0.16.0)
- [x] `protected` keyword in `schema.qail`
- [x] `TypedColumn<T, P>` with `Policy` generic
- [x] `Public` and `Protected` marker traits
- [x] `CapQuery::column_protected()` with `PolicyAllowedBy<C>` check
- [x] Compile-time failure verified via type system

---

## 2. SaaS Multi-Tenant Isolation (RLS) ✅

### Phase 1: Driver-Level Context ✅ (v0.14.21)
- [x] `RlsContext` struct in `core/src/rls.rs` — tenant_id, agent_id, is_super_admin
- [x] `PgDriver.set_rls_context(ctx)` — calls `set_config()`
- [x] `PgDriver.clear_rls_context()` — resets to safe defaults

### Phase 2: Pool-Level RLS Acquisition ✅ (v0.15.6)
- [x] `PgPool.acquire_with_rls(ctx)` — acquire + set context in one call
- [x] `PooledConnection` auto-clears RLS on Drop — no stale tenant leaks

### Phase 3: Policy Definition API ✅ (v0.15.6)
- [x] `RlsPolicy` builder in `core/src/migrate/policy.rs`
- [x] `AlterOp::ForceRowLevelSecurity` + builders
- [x] SQL transpiler in `core/src/transpiler/policy.rs`
- [x] `rls_setup_sql()` — ENABLE + FORCE + CREATE POLICY in one call

### Phase 4: AST-Level Query Injection ✅ (v0.15.6)
- [x] `TenantRegistry` + `TENANT_TABLES` global in `core/src/rls/tenant.rs`
- [x] Auto-detect via `from_build_schema()` — tables with `tenant_id` auto-register
- [x] `Qail::with_rls(ctx)` — GET/SET/DEL → filter, ADD → payload
- [x] Super admins + unregistered tables bypass injection

---

## 3. Schema DDL — Full PostgreSQL Coverage ✅

### Phase 1: Core Objects ✅ (v0.15.9)
- [x] CREATE/DROP EXTENSION — `extension "uuid-ossp" schema public version "1.1"`
- [x] CREATE TYPE AS ENUM / ALTER TYPE ADD VALUE / DROP TYPE
- [x] CREATE/ALTER/DROP SEQUENCE — `sequence order_seq { start 1000 increment 1 cache 10 cycle }`
- [x] CREATE/DROP TABLE with all column properties (PK, FK, NOT NULL, defaults, CHECK)
- [x] Multi-column foreign keys — `foreign_key (a, b) references t(x, y)`
- [x] Expression indexes — `index idx on users ((lower(email)))`

### Phase 2: Programmable Objects ✅ (v0.15.9)
- [x] CREATE/DROP VIEW + MATERIALIZED VIEW — `view name $$ SELECT ... $$`
- [x] CREATE/DROP FUNCTION (PL/pgSQL with `$$` body)
- [x] CREATE/DROP TRIGGER — `trigger trg on users before update execute func`
- [x] GRANT/REVOKE — `grant select, insert on users to app_role`
- [x] COMMENT ON TABLE/COLUMN — `comment on users.email "Primary contact"`
- [x] `enable_rls` / `force_rls` table directives

### Phase 3: RLS Policy Definition ✅ (v0.18.5)
- [x] Policy syntax in `.qail` — `policy name on table for cmd using $$ ... $$ with_check $$ ... $$`
- [x] Permissive + Restrictive policies
- [x] Per-command scope: ALL, SELECT, INSERT, UPDATE, DELETE
- [x] Role targeting: `to app_user`

---

## 4. Database Introspection — Fully AST-Native ✅

### Phase 1: Core Table Introspection ✅ (v0.14.8)
- [x] `qail pull --url postgres://...` — introspects live database → `schema.qail`
- [x] Tables, columns, types, defaults, constraints, indexes
- [x] Identity columns (GENERATED ALWAYS AS IDENTITY)
- [x] Foreign keys with actions (CASCADE, SET NULL, RESTRICT, etc.)
- [x] CHECK constraints (comparison, between, compound)

### Phase 2: Programmable Objects ✅ (v0.15.9)
- [x] Views + materialized views
- [x] Functions — `Qail::get("information_schema.routines")` + `Qail::get("information_schema.parameters")`
- [x] Triggers — `Qail::get("information_schema.triggers")`
- [x] Grants/permissions
- [x] Sequences, enums, extensions, comments

### Phase 3: Zero `fetch_raw` ✅ (v0.18.5)
