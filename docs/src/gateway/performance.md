# Performance & Observability

The gateway is built for production throughput with prepared statement caching, query caching, rate limiting, and full observability.

---

## Query Cache

LRU cache with configurable TTL and automatic table-level invalidation.

```toml
[gateway.cache]
enabled = true
max_entries = 1000
ttl_secs = 60
```

### Behavior

- **Cache key:** Normalized query string + auth context hash
- **Invalidation:** Automatic on any mutation (`INSERT`, `UPDATE`, `DELETE`) to the same table
- **Eviction:** LRU when capacity is reached
- **TTL:** Configurable per-entry time-to-live
- **Correctness:** Concurrent reads during a mutation never serve stale data — invalidation is atomic

### Cache Headers

Responses include cache status headers:

```
X-Cache: HIT                    # Served from cache
X-Cache: MISS                   # Fresh query executed
```

---

## Prepared Statement Caching

The gateway caches prepared statements per query shape, eliminating repeated parse overhead. This is separate from the query cache — it caches the PostgreSQL server-side prepared statement, not the result.

---

## Rate Limiting

Built-in token-bucket rate limiter keyed by client IP:

```toml
[gateway]
rate_limit_rate = 100.0         # Tokens refilled per second
rate_limit_burst = 200          # Maximum burst capacity
```

When exceeded, the gateway returns:

```
HTTP/1.1 429 Too Many Requests
Retry-After: 1
```

```json
{
  "error": {
    "code": "RATE_LIMITED",
    "message": "Too many requests",
    "status": 429
  }
}
```

---

## Request Timeouts

All queries have a configurable timeout (default: 30 seconds, set via `statement_timeout_ms` in `qail.toml`). Long-running queries are cancelled and return:

```json
{
  "error": {
    "code": "TIMEOUT",
    "message": "Request timed out",
    "status": 408
  }
}
```

---

## Prometheus Metrics

```
GET /metrics
```

Exposes request counts, latencies (p50/p95/p99), error rates, cache hit ratios, and connection pool stats in Prometheus format.

---

## Request Tracing

Every response includes tracing headers:

```
X-Request-Id: req-uuid-...       # Unique request identifier
X-Response-Time: 12ms            # Duration
```

---

## Health Check

```
GET /health
```

