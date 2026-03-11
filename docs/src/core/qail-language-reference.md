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
SELECT id FROM docs WHERE active = true
```

Comment markers inside a string literal are **not** stripped:

```qail
get docs fields id where body = "alpha -- beta /* gamma */"
```
```sql
SELECT id FROM docs WHERE body = 'alpha -- beta /* gamma */'
```

The same holds inside a triple-quoted string:

```qail
get docs fields id where body = '''alpha -- beta /* gamma */'''
```
```sql
SELECT id FROM docs WHERE body = 'alpha -- beta /* gamma */'
```

Dollar-quoted bodies are also protected, which is what makes `do` blocks safe:

```qail
do $$ BEGIN RAISE NOTICE '-- not a comment /* still body */'; END; $$ language plpgsql
```
```sql
DO $$  BEGIN RAISE NOTICE '-- not a comment /* still body */'; END;  $$ LANGUAGE plpgsql
```

### 2.3 `table[filter]` desugaring

`desugar_bracket_filter` rewrites a bracket immediately after the table name into a `where`
clause: `action table[cond] rest` becomes `action table rest where cond`. If the query already
has a `where`, the bracket filter is appended with `AND`.

So `get users[active = true]` is textually rewritten to `get users where active = true`
before parsing — there is no bracket production in the grammar at all.

The rewrite is guarded. It does **not** fire when the text before the bracket already contains
` where `, ` fields `, ` having `, ` order `, ` limit `, ` offset `, or ` join `. This is what
keeps array and JSON literals in clause position intact:

```qail
get users fields id where tags && '["a","b"]'
```
```sql
SELECT id FROM users WHERE tags && '["a","b"]'
```

---

## 3. Keyword reference

Grouped by construct, extracted from the grammar productions.

| Construct | Keywords |
|-----------|----------|
| Actions | `get`, `export`, `set`, `del`, `delete`, `add`, `insert`, `merge`, `make`, `create`, `cnt`, `count`, `distinct` |
| Projection | `fields`, `*`, `as` |
| Filtering | `where`, `and`, `or`, `exists`, `not exists` |
| Aggregate filtering | `having`, `filter` |
| Joins | `join`, `inner`, `left`, `right`, `on` |
| Ordering / paging | `order`, `by`, `asc`, `desc`, `limit`, `offset` |
| Insert | `values`, `from`, `conflict`, `update`, `nothing` |
| Update | `values` |
| Merge | `only`, `using`, `on`, `when`, `matched`, `not`, `by`, `source`, `target`, `then`, `update`, `insert`, `overriding`, `system`, `user`, `value`, `default`, `values`, `delete`, `do`, `nothing` |
| CTEs | `with`, `recursive`, `as` |
| Transactions | `begin`, `commit`, `rollback` |
| Session | `session`, `set`, `show`, `reset` |
| Procedural | `call`, `do` |
| DDL | `index`, `unique`, `on`, `primary`, `key` (in query position `unique` *trails* the column list — §4.14) |
| Window functions | `over`, `partition`, `by`, `order`, `rows`, `range`, `between`, `unbounded`, `preceding`, `current`, `row`, `following` |
| Case expressions | `case`, `when`, `then`, `else`, `end` |
| Special functions | `extract`, `substring`, `from`, `for` |
| Literals | `true`, `false`, `null` |
| Interval units | `s`, `m`, `h`, `d`, `w`, `mo`, `y` |

Keywords are case-insensitive (`tag_no_case` throughout). Lowercase is conventional.

---

## 4. Constructs

### 4.1 `get` — SELECT

Bare `get` selects everything. `fields *` is equivalent to omitting `fields`.

```qail
get users
```
```sql
SELECT * FROM users
```

```qail
get users fields *
```
```sql
SELECT * FROM users
```

```qail
get users fields id, email
```
```sql
SELECT id, email FROM users
```

### 4.2 `fields` — projection

Comma-separated expressions, or `*`. Expressions are allowed, not just column names.

```qail
get users fields COALESCE(name, 'fallback'), CASE WHEN active = true THEN 1 ELSE 0 END
```
```sql
SELECT COALESCE(name, 'fallback'), CASE WHEN active = true THEN 1 ELSE 0 END FROM users
```

### 4.3 `where` — filtering

`where col op value [and|or col op value ...]`.

```qail
get users fields * where active = true
```
```sql
SELECT * FROM users WHERE active = true
```

```qail
get users fields * where active = true and role = "admin"
```
```sql
SELECT * FROM users WHERE active = true AND role = 'admin'
```

`or` groups are parenthesised in the output:

```qail
get users fields * where active = true or role = "admin"
```
```sql
SELECT * FROM users WHERE (active = true OR role = 'admin')
```

**Mixing `and` and `or` in one flat chain is not supported.** See §6.

### 4.4 `order by`, `limit`, `offset`

Sort direction defaults to `ASC` when omitted.

```qail
get users fields * order by name
```
```sql
SELECT * FROM users ORDER BY name ASC
```

```qail
get users fields * order by created_at desc
```
```sql
SELECT * FROM users ORDER BY created_at DESC
```

```qail
get users fields * order by id asc
```
```sql
SELECT * FROM users ORDER BY id ASC
```

```qail
get users fields * limit 10
```
```sql
SELECT * FROM users LIMIT 10
```

```qail
get users fields * offset 20
```
```sql
SELECT * FROM users OFFSET 20
```

```qail
get users fields * limit 10 offset 20
```
```sql
SELECT * FROM users LIMIT 10 OFFSET 20
```

### 4.5 Joins

`[left|right|inner] join <table> on <col> = <col>`. **A bare `join` means `LEFT JOIN`.**

```qail
get users join posts on users.id = posts.user_id fields id, title
```
```sql
SELECT id, title FROM users LEFT JOIN posts ON users.id = posts.user_id
```

```qail
get users inner join posts on users.id = posts.user_id fields id, title
```
```sql
SELECT id, title FROM users INNER JOIN posts ON users.id = posts.user_id
```

```qail
get orders right join customers on orders.customer_id = customers.id
```
```sql
SELECT * FROM orders RIGHT JOIN customers ON orders.customer_id = customers.id
```

### 4.6 `set` — UPDATE

`set <table> values col = val, col2 = val2 where ...`. The `values` clause carries the
assignments and must come before `where`.

```qail
set users values verified = true where id = $1
```
```sql
UPDATE users SET verified = true WHERE id = $1
