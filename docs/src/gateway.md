# Qail Gateway

Qail Gateway is an **auto-REST API server** that turns your PostgreSQL database into a full-featured API — with zero backend code. Point it at a database, get instant CRUD, real-time subscriptions, and enterprise security.

**Full-featured data API** — without GraphQL complexity. Binary AST protocol instead of string-based queries.

## Quick Start

```bash
# Set your database URL and run
DATABASE_URL=postgres://user:pass@localhost:5432/mydb cargo run --release
```

The gateway auto-discovers all tables and exposes them as REST endpoints:

```
GET    /api/{table}              # List (with filters, sort, pagination)
GET    /api/{table}/:id          # Get by ID
POST   /api/{table}              # Create
PATCH  /api/{table}/:id          # Update
DELETE /api/{table}/:id          # Delete
GET    /api/{table}/_explain     # EXPLAIN ANALYZE
GET    /api/{table}/aggregate    # Aggregations
GET    /api/{table}/:id/{child}  # Nested resources (FK-based)
POST   /api/rpc/{function}       # Function RPC with JSON args
```

## Query API

### Filtering

All filter operators are supported as query parameters:

```
GET /api/orders?status=paid                              # Exact match
GET /api/orders?total=gt.100                             # Greater than
GET /api/orders?total=gte.50&total=lte.200               # Range
GET /api/orders?status=in.(paid,shipped)                 # IN list
GET /api/orders?name=like.*ferry*                        # Pattern match
GET /api/orders?name=ilike.*FERRY*                       # Case-insensitive
GET /api/orders?notes=is_null                            # NULL check
GET /api/orders?status=ne.cancelled                      # Not equal
GET /api/orders?tags=contains.premium                    # Array contains
```

### Full-Text Search

```
GET /api/products?search=ferry+bali                      # Search all text columns
GET /api/products?search=ferry&search_columns=name,desc  # Search specific columns
```

Uses PostgreSQL's `to_tsvector` / `websearch_to_tsquery` — supports natural language queries.

### Sorting

```
GET /api/orders?sort=created_at                          # Ascending (default)
GET /api/orders?sort=-total                              # Descending (prefix -)
GET /api/orders?sort=-status,created_at                  # Multi-column
```

### Pagination

```
GET /api/orders?limit=25&offset=50                       # Offset-based
GET /api/orders?limit=25&cursor=eyJpZCI6...              # Cursor-based
```

### Distinct

```
GET /api/orders?distinct=status                          # Distinct values
```

## Relationships & Expansion

### FK-Based JOIN Expansion

Automatically resolves foreign key relationships with `?expand=`:

```
GET /api/orders?expand=users                              # Inline user object
GET /api/orders?expand=users,operators                    # Multiple relations
GET /api/orders?expand=nested:users                       # Nested FK expansion
```

Response includes the full related object inline — **no N+1 queries**. The gateway performs a server-side JOIN.

`expand=` is for forward (many-to-one / one-to-one) relations. For reverse one-to-many expansion, use `nested:` to avoid parent-row duplication.

### Nested Resource Routes

Access child resources through parent:

```
GET /api/operators/:id/orders                             # All orders for operator
GET /api/users/:id/bookings?status=confirmed              # Filtered child resources
```

## Mutations

### Create

```bash
# Single insert
curl -X POST /api/orders -d '{"user_id": "...", "total": 100}'

# Batch insert
curl -X POST /api/orders -d '[{"total": 100}, {"total": 200}]'
```

### Update

```bash
curl -X PATCH /api/orders/:id -d '{"status": "shipped"}'
```

