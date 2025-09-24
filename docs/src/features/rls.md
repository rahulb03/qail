# Row-Level Security (RLS)

QAIL carries tenant/user scope through the AST and driver pipeline, then
`qail-pg` sets transaction-local PostgreSQL GUCs before executing tenant
queries. PostgreSQL RLS policies remain the database enforcement boundary.

This gives application code a tenant-first API while keeping row isolation in
the database:

```rust
use qail_core::prelude::*;

let ctx = RlsContext::tenant(tenant_id).with_user(user_id);

// Application startup: declare the complete AST-scoping registry once.
qail_core::rls::init_scope_registries_from_tables(
    &[("bookings", "tenant_id")],
    &[],
)?;

let query = Qail::get("bookings")
    .columns(["id", "status", "total"])
    .eq("status", "confirmed")
    .with_rls(&ctx)?;

let rows = driver.fetch_all(&query).await?;
```

## The Problem

Multi-tenant apps fail when row ownership is treated as a convention:

```rust
// Easy to remember in one handler
let sql = "SELECT * FROM bookings WHERE tenant_id = $1";

// Easy to forget in another handler
let sql = "SELECT * FROM invoices";
```

QAIL does not replace PostgreSQL RLS. It makes the tenant context explicit in
the query/connection lifecycle so app code does not hand-roll scope setup on
every call.

## Declare The Isolation Mode At Startup

`with_rls()` refuses to run until the process explicitly chooses its isolation
mode. This prevents a missing registry initialization from turning every call
into an unscoped query.

For a process that owns a parsed `schema.qail`, initialize both scope
registries from that schema:

```rust
let source = std::fs::read_to_string("schema.qail")?;
let schema = qail_core::migrate::parse_qail(&source)?;
let counts = qail_core::rls::init_scope_registries(&schema)?;
```

Embedded applications without a schema file can declare tables directly:

```rust
qail_core::rls::init_scope_registries_from_tables(
    &[("orders", "tenant_id")],
    &[("listings", "seller_id")],
)?;
```

Two explicit no-injection modes are available:

- `declare_policy_only_isolation(reason)` for applications that deliberately
  rely on PostgreSQL policies alone.
- `declare_no_scoped_tables(reason)` for a normal API whose schema genuinely
  contains no tenant- or owner-scoped tables.

The first declaration seals the process mode. Conflicting declarations fail,
and unavailable registry state is an error rather than an empty registry.

## Tenant And Owner Table Declarations

Tenant scope is inferred only from a literal `tenant_id` column. User/owner
scope is always explicit:

```qail
table orders {
  id UUID primary_key
  tenant_id UUID not_null
  enable_rls
}

table listings {
  id UUID primary_key
  seller_id UUID not_null
  owner seller_id
  enable_rls
}
```

For `orders`, `with_rls()` injects `tenant_id = ctx.tenant_id`. For `listings`,
it injects `seller_id = ctx.user_id`. A table may carry both declarations; both
predicates then apply. Missing required context returns `RlsScopeMissing`
instead of executing an unscoped query. Owner columns are never inferred from
names such as `user_id` or `seller_id`.

## Context Constructors

| Constructor | Scope | Use case |
|-------------|-------|----------|
| `RlsContext::tenant(id)` | One tenant | Normal SaaS tenant scope |
| `RlsContext::tenant(id).with_user(user_id)` | Tenant plus end user | Tenant dashboards with user-owned rows |
