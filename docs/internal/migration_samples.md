# Migration Multi-File Samples

Working test commands for `qail migrate` validated against a local PostgreSQL database.

## Schema Files

### `v1.qail` — Initial State

```qail
# 4 tables, 2 indexes, FK relationships

table _test_operators {
  id uuid primary_key
  name text not_null
  email text not_null unique
  created_at timestamptz not_null default NOW()
}

table _test_vessels {
  id uuid primary_key
  operator_id uuid not_null references _test_operators(id)
  vessel_name text not_null
  vessel_type text not_null
  capacity i32 not_null default 0
  is_active bool not_null default true
  old_field text nullable
  created_at timestamptz not_null default NOW()
}

table _test_routes {
  id uuid primary_key
  operator_id uuid not_null references _test_operators(id)
  origin text not_null
  destination text not_null
  distance_km decimal nullable
  created_at timestamptz not_null default NOW()
}

table _test_to_drop {
  id serial primary_key
  data text nullable
}

index idx_test_vessels_operator on _test_vessels (operator_id)
index idx_test_routes_operator on _test_routes (operator_id)
```

### `v2.qail` — Target State

```qail
# Changes from v1:
#   1. _test_vessels: rename old_field -> legacy_notes
#   2. _test_vessels: add description (TEXT, nullable)
#   3. _test_vessels: change capacity from i32 to i64
#   4. _test_routes: drop distance_km column
#   5. _test_to_drop: dropped entirely
#   6. _test_schedules: new table (with FK to vessels and routes)
#   7. New indexes on _test_schedules
#   8. Drop idx_test_routes_operator index

table _test_operators {
  id uuid primary_key
  name text not_null
  email text not_null unique
  created_at timestamptz not_null default NOW()
}

table _test_vessels {
  id uuid primary_key
  operator_id uuid not_null references _test_operators(id)
  vessel_name text not_null
  vessel_type text not_null
  capacity i64 not_null default 0
  is_active bool not_null default true
  legacy_notes text nullable
  description text nullable
  created_at timestamptz not_null default NOW()
}

table _test_routes {
  id uuid primary_key
  operator_id uuid not_null references _test_operators(id)
  origin text not_null
  destination text not_null
  created_at timestamptz not_null default NOW()
}

table _test_schedules {
  id uuid primary_key
  vessel_id uuid not_null references _test_vessels(id)
  route_id uuid not_null references _test_routes(id)
  departure_at timestamptz not_null
  arrival_at timestamptz not_null
  price_cents i64 not_null default 0
  status text not_null default 'draft'
  created_at timestamptz not_null default NOW()
}

index idx_test_vessels_operator on _test_vessels (operator_id)
index idx_test_schedules_vessel on _test_schedules (vessel_id)
index idx_test_schedules_route on _test_schedules (route_id)

rename _test_vessels.old_field -> _test_vessels.legacy_notes
drop _test_routes.distance_km confirm
drop _test_to_drop confirm
```

### `seed.qail` — Test Data

```qail
# Operators
add _test_operators fields id, name, email values 'a0000000-0000-0000-0000-000000000001', 'Demo Operator', 'demo@example.com'
add _test_operators fields id, name, email values 'a0000000-0000-0000-0000-000000000002', 'Test Operator', 'test@example.com'

# Vessels
add _test_vessels fields id, operator_id, vessel_name, vessel_type, capacity, old_field values 'b0000000-0000-0000-0000-000000000001', 'a0000000-0000-0000-0000-000000000001', 'KM Tuna Express', 'ferry', 200, 'some old note'
add _test_vessels fields id, operator_id, vessel_name, vessel_type, capacity values 'b0000000-0000-0000-0000-000000000002', 'a0000000-0000-0000-0000-000000000002', 'MV Bali Star', 'speedboat', 50

# Routes (with distance_km that will be dropped)
