# QAIL Language Reference

The authoritative reference for QAIL v2 text syntax. Read top to bottom.

Every QAIL snippet on this page is **verified**: it was run through the real parser and
transpiler, and the SQL shown is the exact SQL that was produced. Nothing here is invented.

Examples are fenced as ```qail and are checked on every build by
`cargo run -p qail-core --example knowledge_export` — if one stops parsing, the build fails.
Every QAIL snippet on this page carries a ```qail fence. The exceptions are §6, which documents
inputs the parser *rejects*, and the grammar skeletons in §1 and §4.14, which are shapes rather
than queries; both are fenced as ```text precisely so they are not checked.
Source of truth: `docs/generated/verified-examples.json`, `docs/generated/invalid-examples.json`,
`docs/generated/grammar-productions.json`, and `core/src/parser/`.

---

## 1. Shape of a query

```text
[with <ctes>] <action> [distinct [on (...)]] <table> [joins] [values ...] [fields ...]
              [from (...) | values ...] [where ...] [having ...] [conflict ...]
              [order by ...] [limit N] [offset N]
```

The action and the table are separated by whitespace. Everything after the table is optional.

### Actions

| Action | Aliases | Produces |
|--------|---------|----------|
| `get` | — | `SELECT` |
| `add` | `insert` | `INSERT` |
| `set` | — | `UPDATE` |
| `del` | `delete` | `DELETE` |
| `merge` | — | `MERGE INTO` |
| `export` | — | `SELECT` (export pipeline) |
| `cnt` | `count` | aggregate count |
| `make` | `create` | `CREATE TABLE` |

`set` has **no** alias. `update` is *not* accepted as an action — `update users values ...`
is a parse error. The complete alias table is `core/src/parser/grammar/base.rs`; `update` appears
in the grammar only as a MERGE arm keyword and inside a `conflict (...) update` clause.

Standalone commands that do **not** take a table: `begin`, `commit`, `rollback`,
`session set/show/reset`, `call`, `do`, and `index ... on ...` (§4.14).

### Clause order is fixed

The parser is a recursive-descent pipeline that tries clauses in a **fixed order**
(`core/src/parser/grammar/mod.rs`, `parse_root`). Writing clauses out of order does not
reorder them — it fails, and the leftover text is reported as trailing content.

The order is:

1. `join` / `inner join` / `left join` / `right join`
2. `values` — **`set` only** (the assignment list)
3. `fields`
4. `from (...)` or `values ...` — **`add` only**
5. `where`
6. `having` — aggregate conditions; grouping comes from `fields`, see §6.4
7. `conflict` — **`add` only**
8. `order by`
9. `limit`
10. `offset`

Note that **joins come before `fields`**, unlike SQL:

```qail
get users join posts on users.id = posts.user_id fields id, title
```
```sql
SELECT id, title FROM users LEFT JOIN posts ON users.id = posts.user_id
```

A full chain in canonical order:

```qail
get users fields id, name, email where active = true order by created_at desc limit 10
```
```sql
SELECT id, name, email FROM users WHERE active = true ORDER BY created_at DESC LIMIT 10
```

---

## 2. Preprocessing (happens before the grammar sees your query)

Three transformations run before parsing. **None of them are visible in the grammar**, so you
cannot infer them from the clause rules. All three are in `core/src/parser/`.

### 2.1 Input size limit

`MAX_INPUT_LENGTH = 64 * 1024` bytes (`core/src/parser/mod.rs`). Input is trimmed, then
rejected before recursive descent if it exceeds 64 KB:

```text
Input too large: N bytes (max 65536 bytes)
```

The limit exists because the recursive-descent parser has no depth limit; 64 KB is not enough
to encode enough nesting to blow the stack.

### 2.2 Comment stripping

`strip_sql_comments` removes `-- line comments` and `/* block comments */` **before** parsing.
It is quote-aware: comment markers inside single quotes, double quotes, and triple-quoted
strings are preserved as data.

```qail
get docs -- outside line comment
fields id /* outside block comment */ where active = true
```
```sql
