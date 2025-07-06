# Authentication & Security

The gateway provides multiple layers of security: JWT authentication,
PostgreSQL Row-Level Security integration, native operation/column access
policy, gateway route policy compatibility, and query allow-listing.

> **Note:** Webhook-based authentication has been removed. JWT (`JWT_SECRET`) is the only supported authentication mechanism. If your reverse proxy needs to authenticate, forward user identity within the JWT — not via custom headers.

---

## JWT Authentication

The gateway validates JWT tokens and extracts tenant context for RLS.

Set `JWT_SECRET` as an environment variable:

```bash
export JWT_SECRET="your-hs256-secret"
```

The extracted claims (`tenant_id`, `user_id`, `role`) are set as PostgreSQL session variables before every query, enabling native RLS enforcement:

```sql
set_config('app.current_tenant_id', '<from JWT>', true);
set_config('app.current_user_id', '<from JWT>', true);
set_config('app.is_super_admin', 'false', true);
```

---

## Header-Based Dev Auth

For development, pass claims directly as headers:

```bash
curl \
  -H "x-user-id: user-123" \
  -H "x-user-role: operator" \
  -H "x-tenant-id: tenant-abc" \
  /api/orders
```

> **Warning:** Header-based auth is only active when `QAIL_DEV_MODE=true` is set.
> This works independently of `JWT_SECRET` — you can have both JWT and dev-mode headers active simultaneously.
> If a `Bearer` token is provided but fails validation, the request is **denied** (not degraded to dev-mode or anonymous).
> Startup is fail-closed in dev mode: gateway boot is rejected unless bind address is localhost and `JWT_SECRET` is set.

---

## Row-Level Security (RLS)

Every query is scoped to the authenticated tenant through PostgreSQL's native
RLS. The gateway sets transaction-local session variables before each query:

```sql
-- Automatically executed before every query:
set_config('app.current_tenant_id', '<from JWT>', true);
set_config('app.current_user_id', '<from JWT>', true);
set_config('app.is_super_admin', 'false', true);
```

Your PostgreSQL RLS policies reference these variables:

```sql
CREATE POLICY tenant_isolation ON orders
  FOR ALL
  USING (tenant_id = current_setting('app.current_tenant_id')::uuid);

ALTER TABLE orders ENABLE ROW LEVEL SECURITY;
ALTER TABLE orders FORCE ROW LEVEL SECURITY;
```

The gateway + RLS combination provides database-level multi-tenancy when the
database policies are enabled and the app role cannot bypass RLS.

> **Important:** Your application database role must be a non-superuser with `NOBYPASSRLS`. Superusers bypass RLS even with `FORCE ROW LEVEL SECURITY`.

---

## Native Access Policy

Fine-grained operation and column control is handled by the native access
policy in `qail_core::access`. Enable it in `qail.toml`:

```toml
[access]
enabled = true
path = "access-policy.toml"
```

Example `access-policy.toml`:

```toml
default_decision = "deny"

[tables.orders]
operations = ["read", "update"]
read_columns = { only = ["id", "status", "total", "created_at"] }
write_columns = { only = ["status"] }
returning_columns = { only = ["id", "status"] }
require_any_role = ["operator", "administrator"]
require_scopes = ["orders:read"]

[tables.users]
operations = ["read"]
read_columns = { only = ["id", "email", "display_name"] }
require_any_role = ["administrator"]
require_scopes = ["users:read"]
```

Policy files may be TOML or JSON. They are checked against the QAIL AST before
execution. See [Access Policy](../features/access-policy.md) for full
semantics, including MERGE/source-query handling and fail-closed expression
rules.

> Migration note: `operator_id` JWT claims are preserved in extra claims but are
> not mapped into `tenant_id`. Use a `tenant_id` claim for tenant scope.

## Gateway Policy Compatibility

The gateway still supports the older YAML route policy engine through
`[gateway].policy` / `policy_path` for compatibility with existing deployments:

```yaml
policies:
  - name: orders_operator_read
    table: orders
    role: operator
    operations: [read]
    filter: "tenant_id = $tenant_id"
    allowed_columns: ["id", "status", "total", "created_at"]
```

For new deployments, prefer native `[access]` policy for vertical permissions
because it lives in `qail-core` and checks the AST command directly.

### Column Permissions

Control which columns each role can read or write:

- **Whitelist:** Only the listed columns are returned/allowed.
- **Blacklist:** All columns except the listed ones are returned/allowed.

Policies are applied at the AST level before the query reaches PostgreSQL — denied columns never leave the database.

### Operation Permissions

Control CRUD operations per role per table:

| Permission | Operations |
|-----------|-----------|
