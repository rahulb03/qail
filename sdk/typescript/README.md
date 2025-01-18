# @qail/client

TypeScript SDK for the [Qail Gateway](https://github.com/qail-io/qail) — a zero-overhead database gateway with compile-time safety.

## Install

```bash
npm install @qail/client
```

## Quick Start

```typescript
import { QailClient } from '@qail/client';

const qail = new QailClient({
  url: 'http://localhost:8080',
  token: 'your-jwt-token',
});

// List users (GET /api/users)
const users = await qail.from('users')
  .select(['id', 'name', 'email'])
  .where('active', 'eq', true)
  .desc('created_at')
  .limit(10)
  .all();

// Get by ID
const user = await qail.from('users').get('uuid-123');

// Insert
await qail.into('users')
  .values({ name: 'Alice', email: 'alice@example.com' })
  .returning('*')
  .exec();

// Update
await qail.update('users')
  .set({ name: 'Alice Updated' })
  .returning('*')
  .exec('uuid-123');

// Delete
await qail.delete('users').exec('uuid-123');
```

## String vs Structured Modes

- Default builder calls (`from`, `where`, `insert`, `update`) send structured REST parameters.
- `query()` and `batch()` are explicit text-DSL modes.
- For strict AST-only execution, pair this SDK with gateway binary/allow-list policies.

## Query Builder API

### Select (from)

```typescript
const orders = await qail.from<Order>('orders')
  .select(['id', 'total', 'status'])
  .where('status', 'in', ['pending', 'confirmed'])
  .where('total', 'gte', 100)
  .asc('created_at')
  .limit(20)
  .offset(40)
  .exec();

// → GET /api/orders?select=id,total,status&status.in=pending,confirmed&total.gte=100&sort=created_at:asc&limit=20&offset=40
```

### FK Expansion (joins)

```typescript
// Flat join (LEFT JOIN)
const ordersWithUsers = await qail.from('orders')
  .expand('users')
  .all();

// Nested JSON objects
const usersWithOrders = await qail.from('users')
  .nested('orders')
  .all();
```

### Aggregation

```typescript
const stats = await qail.from('orders')
  .where('status', 'eq', 'completed')
  .aggregate('sum', 'total', ['operator_id']);

// → GET /api/orders/aggregate?func=sum&column=total&group_by=operator_id&status.eq=completed
```

### Upsert

```typescript
await qail.into('settings')
