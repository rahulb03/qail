# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [3.1.0] - 2026-12-11

3.0.3 was prepared on 2026-11-19 and never published. Its changes ship here.

### Added

- **`Qail::output_index` and `Qail::output_indexes` give a row position by output name.** Rows decode by position. A select list built from a shared constant plus appended columns (`.columns(BOOKING_COLUMNS).column("tenant_id")`) moves every appended position when the constant grows, and a hand-counted index then reads the wrong column without any error. `q.output_index("tenant_id")` takes the position from the finished query: the select list of a `get`, else RETURNING. It returns `OutputIndexError` when no output has that name, when more than one does, when the list has `*` (an empty `get` list is `*`), and when the command has no outputs.

### Changed

- **The MCP Worker caps each invocation at 100 subrequests** (`mcp-worker/wrangler.jsonc`, beside its 200 ms CPU limit). Measured over the 30 days to 2026-10-10: CPU max 61.5 ms, 1.0 subrequests per request. The cap bounds the fan-out of one runaway invocation, where the platform default is 10,000.
- **The gateway reads `policies.yaml` and event triggers with serde-saphyr.** serde_yaml 0.9 depends on unsafe-libyaml, which is unmaintained with no fix (RUSTSEC-2024-0449). Booleans stay strict and merge keys stay rejected. A file with a duplicate map key is now rejected, where the last value used to win, and so is an alias expansion bomb. Quoted `"3"` / `"true"` are now accepted for numeric and bool fields, and `~` for a list reads as empty, like a blank value already did. None of these makes a policy grant more or hide fewer columns.

### Fixed

- **`qail pull` prints a CHECK with its grouping.** `and` / `or` operands were printed bare, so `A AND (B OR (C AND D))` came out `A and B or C and D`, and `(a AND b) OR c` and `a AND (b OR c)` printed the same text. An operand with a different operator, or raw SQL holding `and` / `or`, is now grouped: `a > 0 and (b > 0 or c > 0)`. All 660 CHECKs of a live-schema lab clone pull, parse back and build to the database's meaning.
- **CHECK expressions are read with SQL precedence.** The parser split on the first `and` before `or`, so `a and b or c` built `a AND (b OR c)`. It also tried leaf forms first, so `x <> 'a'::text or y IS NOT NULL` built `x <> 'a'`: the cast was read as a type named `text or y IS NOT NULL`. Now `or` splits first, then `and` (not the one in `BETWEEN .. AND ..`), then `not`, and a cast must name a type. `x IS NULL or x in [..]` is an OR of two operands, and validation checks the column of an `x IS [NOT] NULL` operand.
- **Receipts written by qail 3.0.2 and earlier still match.** A delta whose CHECK those releases read differently compiles to different SQL now, so its stored checksum no longer matched and `qail migrate apply` refused it as drift (2 engine deltas, `x IS NULL or x in [..]`). Receipt checks in apply, receipt validation and rollback also accept the checksum 3.0.2 computes for the unchanged file, and apply prints `(already applied by qail 3.0.2, which read a CHECK in it differently)`. Any other drift still fails.

### Security

- **Cargo.lock moves off the versions with published advisories.** rustls 0.23.46 (RUSTSEC-2026-0346, -0347, -0348, -0349), rustls-webpki 0.103.16 (-0382), webpki-roots 1.0.11 (-0381), ctutils 0.4.7 (-0385), zstd 0.14.3 through async-compression 0.4.51 (-0391, -0398, -0403, -0410), serde_json 1.0.157 (-0649, -0650), url 2.5.9 (-0592) and hyper 1.13.1, which no longer depends on pin-utils (-0441).
- **chrono stays until 4.0.** It is listed unmaintained (RUSTSEC-2026-0543) with no patched version. It is public API in qail-pg (the `chrono` feature, `FromPg` / `ToPg`, `PgRow::datetime`), qail-core (`ColumnValue`, generated column types) and qail-workflow (context timestamps), so removing it is a breaking change. `deny.toml` ignores that one advisory ID; any other advisory still fails the check.

## [3.0.2] - 2026-10-11

### Fixed

- **`qail pull` keeps TRUNCATE triggers.** It listed triggers from `information_schema.triggers`, which shows INSERT, UPDATE and DELETE events only. A trigger whose one event is TRUNCATE was dropped without a LOSSY PULL entry, and `AFTER INSERT OR TRUNCATE` came out as `after insert`. TRUNCATE now comes from `pg_trigger`: as one more event of a listed trigger, or as the whole trigger (`trigger t on x before truncate for_each_statement execute f`). A TRUNCATE-only trigger with a WHEN condition is listed as lossy rather than written.

## [3.0.1] - 2026-10-10

### Changed

- **`PooledConnection::release()` logs a COMMIT the server rolled back.** It discarded `release_checked()`'s error, so a COMMIT answered with `ROLLBACK` (a statement in the transaction had failed, and none of its writes were kept) left no trace; failed resets were already logged. It now emits `pool_release_rolled_back` at warn with the caller's file and line. `release()` is a `#[track_caller]` function returning `impl Future<Output = ()> + Send`, so `conn.release().await` compiles unchanged.

### Fixed

- **Schema validation no longer reports real columns of a compound CHECK as missing.** `Schema::validate()` (run by `qail check` and by `qail migrate apply` on every delta) read the IN column the parser keeps for `x IS NULL or x in [...]`, which is `x IS NULL or x`, and the literal right side of `is_active = false` or `seats = 0` as column names. It now checks the identifiers inside such an expression and skips literals. A plain column reference is checked as before, so validation only got narrower: a schema that passed still passes. The parsed CHECK and the SQL it renders are unchanged, so migration checksums are too.

## [3.0.0] - 2026-10-06

3.0 changes public AST types. Code that builds `Qail`, `Expr` or schema types with struct literals, or matches their enums exhaustively, needs the edits under **Changed (3.0 — migration notes)**. Code that uses the builder methods compiles unchanged.

### Security

- **`ON CONFLICT DO UPDATE` keeps the RLS guard.** 2.x recorded the tenant/owner guard in `OnConflict.where_conditions`, but the native encoder never sent it, so a scoped upsert could overwrite another tenant's conflicting row; `with_rls()` before `on_conflict_update()` also lost the guard. The guard is now encoded (ANDed with command filters) and kept by the conflict builders in either order. A DO UPDATE that lacks a recorded guard, or that assigns a scoped column, is rejected. A conflict with another tenant's row, or a row whose tenant is NULL, now updates 0 rows.
- **`with_rls()` stamps INSERT ... SELECT.** It used to add a VALUES payload that the native encoder rejected, while the preview SQL inserted the row with a NULL tenant. The scope columns are now written into the source projection after the source itself is scoped. Unsupported source shapes return `RlsInsertSelectUnsupported`, and a scoped INSERT changed after `with_rls()` is rejected by both SQL renderers (`RlsAppliedInsertScopeInvalid`).
- **`OVERRIDING USER VALUE` is refused on scoped tables.** PostgreSQL discards supplied identity values under it, so an identity tenant or owner column lost its stamp. `with_rls()` (`RlsInsertOverridingUserValueDenied`), MERGE (`RlsMergeOverridingUserValueDenied`) and the gateway tenant guard reject it; `OVERRIDING SYSTEM VALUE` keeps the stamp.
- **`with_rls()` refuses TRUNCATE and LOCK on registered tables** (`RlsWholeTableActionDenied`).
- **Native `CREATE VIEW` emits `security_invoker`.** The option was dropped on execution, so such a view read RLS tables with its owner's privileges.
- **A cached prepared statement is reused only for identical SQL.** The per-connection cache keyed statements by a 64-bit SipHash of the SQL and reused the name on a key hit without comparing text, so a collision ran one query as another. `42P05` now closes and re-parses the name, and typed prepared handles carry their SQL and error on a mismatch.
- **Gateway caches and allow-lists match on the full AST.** Cache keys hash the whole AST, so the anonymous scope no longer shares keys with a tenant named `_anon`. Allow-list entries are parsed at load and matched by AST equality; SQL or unparsable lines admit nothing and are reported at startup (`docs/src/gateway/auth.md`). Queries that take row locks anywhere in the tree are never cached, and the WebSocket query and live-query surfaces reject them.

### Changed (3.0 — migration notes)

- **`Qail` boxes its DDL definitions.** `index_def`, `function_def`, `trigger_def` and `policy_def` are `Option<Box<..>>`; wrap struct-literal values in `Box::new`. Reads through these fields and the JSON form are unchanged. `Qail` is 984 bytes (2.0.5: 1512); builders move it by value, so deep async call chains need less stack.
- **`Qail` gains fields:** `from_source`, `returning_aliases`, `conflict_update_scope`, `lock_nowait`, `lock_of`, `view_security_barrier` and `view_check_option`. Struct literals without `..Default::default()` must set them.
- **`Expr::JsonAccess.path_segments` is `Vec<(JsonPathSegment, bool)>`, and `"0".into()` is now an object key.** 2.x rendered any segment whose text parses as an integer as an array index (`->0`). `From<&str>` and `From<String>` always build `JsonPathSegment::Key`, which renders `->'0'` and reads NULL on a JSON array, so code that built `(String, bool)` segments with `.into()` keeps compiling but no longer matches array elements. Use `JsonPathSegment::from_path_text` for the 2.x rule (integer text is an index, other text a key) or `JsonPathSegment::Index`. String paths (`.path("items.0.name")`, `json_path`) and plain-string serde segments already apply `from_path_text`.
- **Expression types:** `Expr::Aggregate` gains `args`, `order_by` and `within_group`; `Expr::Window` gains `filter`; `WindowFrame` gains `exclude`. `Expr` gains `ArraySlice`, `Default` and `FunctionArg`, and `Operator`/`BinaryOp` gain the operators listed under Added.
- **Schema and command types:** `TableConstraint` gains `TemporalKey`, `Check` and `Exclude`; `ForeignKey` gains match/ON DELETE/validity options and `period`; `IndexDef` gains `nulls_not_distinct` and `storage_params`; `FunctionDef` gains `options`; `SchemaTriggerDef` gains `execute_args`; `Action` gains `AlterSequence`; `OnConflict` gains `constraint`; `MergeAction::Insert` and `MergeSource::Table` gain fields.
- **`QailBuildError` gains variants:** `RlsAppliedInsertScopeInvalid`, `RlsInsertSelectUnsupported`, `RlsInsertOverridingUserValueDenied`, `RlsMergeOverridingUserValueDenied` and `RlsWholeTableActionDenied`.
- **The text wire writes v1 only when it round-trips exactly.** v1 is the canonical display text, which drops INSERT values, DISTINCT, set operations and locks, so a command could decode as a different one. `encode_cmd_text`/`encode_cmds_text` fall back to v2 AST JSON. A command carrying applied upsert scope uses a versioned envelope (JSON, QWB3 binary, `QAIL-CMD/2` text) that 2.x readers reject. Migration checksums hash what they hashed before, so applied migrations report no drift.
- **RETURNING:** preview SQL and the native encoder agree. No list or an empty list emits nothing, and `returning_all()` emits `RETURNING *`.
- **Decoding refuses lossy conversions.** `Vec<T>` rejects array shapes it cannot hold (more than one dimension, non-default lower bounds, NULL elements); use `PgArray<T>`. chrono conversions error on `infinity` instead of clamping, and ambiguous SQL/Postgres DateStyles and time-zone abbreviations error.
- **`qail pull` writes what the server has.** Columns come in `attnum` order, types use the server's exact names, and function options, trigger WHEN clauses, transition tables and function arguments, view `security_barrier`/`check_option`, NOT VALID/NOT ENFORCED constraints, temporal keys, sequences and index storage parameters are kept. Objects it cannot represent (for example constraint triggers, or schemas other than `public`) are listed in a `LOSSY PULL` header, cross-schema column types stop the pull, and it refuses to write a `schema.qail` that does not parse back. A file pulled by 3.0 can use syntax that 2.x does not parse, so upgrade every reader before pulling with 3.0.
- **Native DDL emits declared VARCHAR and JSON types as written.**

### Added

- **Aggregates and windows:** expression arguments (`SUM(price * quantity)`), `STRING_AGG(value, delimiter)`, aggregate `ORDER BY`, `WITHIN GROUP` with `PERCENTILE_CONT`, `PERCENTILE_DISC` and `MODE`, `FILTER` on aggregates and before `OVER`, `GROUPS` frames, frame `EXCLUDE` and interval `RANGE` offsets.
- **Operators:** `IS [NOT] DISTINCT FROM`, `IS [NOT] TRUE/FALSE/UNKNOWN`, `[NOT] BETWEEN SYMMETRIC`, JSONPath `@?` and `@@` (with `CAST(.. AS jsonpath)`; bare `@@` stays full-text search), range/network `-|-`, `<<`, `>>`, `&<`, `&>`, `<<=`, `>>=`, and bitwise `&`, `|`, `#`, `<<`, `>>` in expressions.
- **Queries:** FROM subqueries and set-returning functions with aliases and `WITH ORDINALITY` (`Qail.from_source`), named (`=>`, `:=`) and `VARIADIC` function arguments, array slices, `INTERSECT ALL`/`EXCEPT ALL`, `NOWAIT`/`SKIP LOCKED`/`FOR ... OF`, CTE `MATERIALIZED`/`NOT MATERIALIZED`, `SEARCH` and `CYCLE`.
- **Writes:** write CTEs (INSERT/UPDATE/DELETE bodies with RETURNING) encoded natively, `ON CONFLICT ON CONSTRAINT`, UPDATE targets `col[int]`, `col[column]` and `col.field`, MERGE `DEFAULT`, `ONLY` and INSERT-arm `OVERRIDING`/`DEFAULT VALUES`, and native TRUNCATE, LOCK and EXPLAIN [ANALYZE].
- **PostgreSQL 18:** `WITHOUT OVERLAPS` keys and `PERIOD` foreign keys through schema text, DDL, pull and post-apply verification, and `RETURNING WITH (OLD AS o, NEW AS n)`.
- **Schema:** exclusion constraints, FK `MATCH FULL` and ON DELETE column lists, `NULLS NOT DISTINCT`, index storage parameters, identity options, column collation, virtual and stored generated columns, sequence options and `OWNED BY` (`Action::AlterSequence`), and trigger function arguments (`execute f('a', 42)`).
- **qail-pg decoding:** `PgArray<T>` and `ArrayDimension` keep dimensions, lower bounds and NULL elements in text and binary; binary NUMERIC accepts ±Infinity; escape-format bytea, `24:00`, infinity timestamps and dates, BC dates, second offsets and German DateStyle decode.

### Fixed

- **The pool reset no longer adopts a stale reply.** A caller future dropped after its request reached the server (client disconnect, caller timeout) left that reply on the socket; the reset read it as its own and pooled the connection with the real reply unread, so the next checkout failed with `completion before BindComplete` and `release_checked` could judge a COMMIT by a stale tag. The reset now sends a marker query with a random token and discards every reply cycle before the marker's. A write future dropped mid-frame leaves the connection marked desynced, so it is destroyed instead of reused.
- **Preview SQL and native encoding agree.** Native SELECT sends HAVING with its binds; explicit GROUP BY keys and ROLLUP/CUBE/GROUPING SETS are kept in both paths; aggregate DISTINCT and FILTER survive the DSL; `Value::Bytes` binds as bytea; INSERT/UPDATE previews share the native payload rules; a dotted `Value::String` in JOIN ON binds as a parameter; `t.*` is emitted unquoted; subscripts on non-column bases are parenthesized; GROUP BY binds sit between WHERE and HAVING binds.
- **Expression aliases are written only at projection boundaries**, never inside GROUP BY, HAVING or nested operands.
- **Unsupported forms fail instead of emitting other SQL:** array-membership operators that rendered as `=`, native JSON_TABLE (clear error; it stays preview-only), nonfinite floats in preview and formatter, and JSON paths after non-column bases.
- **Schema round trips keep security metadata.** Partitioned parents keep RLS flags; policy role arrays round-trip as several roles; checked diff refuses unsupported lines and constraint-state, collation, generation and storage-parameter changes; shadow and drift introspection no longer turn temporal keys into column primary-key or unique flags, and the `migrate up` fingerprint includes temporal keys and PERIOD foreign keys.
- **`parse_qail` accepts trigger function arguments.** `qail pull` wrote `execute f('closure')` but the parser accepted only a bare function name, so a pulled schema with argument triggers failed to parse at application startup. The strict migration compiler rejects trigger arguments instead of dropping them.

## [2.0.5] - 2026-09-26

### Fixed

- **Build validation accepts composite foreign keys.** `qail pull` writes a composite foreign key as a table-level `foreign_key (a, b) references t(x, y)` line, which `qail migrate` reads. The build-time parser behind `qail_core::build::validate()` read the line as a column and failed with `Unknown column type '(a,' for column 'foreign_key'`, so a pulled schema with a composite FK broke every downstream build. The line is now parsed with the migrate grammar; malformed lines, column-count mismatches, unknown options and undeclared local columns fail with the table name. The build schema does not record composite keys: `TableSchema::foreign_keys` holds single-column relations only.
- **The build scanner reads past lifetimes and loop labels.** The scanner behind build-time schema validation, the RLS and SuperAdmin audits and the LSP's schema diagnostics kept its own lexer copy that read every `'` as a char literal running to the next one, so the queries after a lifetime or label (`'_`, `'static`, `'outer:`) were never scanned: a column typo passed validation and an unscoped query on an RLS table got no audit warning. It now uses the fixed `rust_lex` helpers. Builds that run validation check more queries and may report errors and audit warnings that were hidden before.
- **ORDER BY may name a projection alias.** `.order_by("total")` after `.column_expr(count().alias("total"))` is valid PostgreSQL; validation no longer reports the alias as a missing column.

## [2.0.4] - 2026-09-23

### Fixed

- **COPY text export drains a frame's rows in one pass.** `copy_export` and the row-streaming variants drained their pending buffer after every row, so each row moved everything still buffered: a `CopyData` frame holding many complete rows cost O(bytes × rows), and a 16 MiB frame of short rows took minutes. Rows are now parsed in place and the consumed prefix is shifted out once. A failing row still leaves the rows after it buffered, and only the unterminated tail can exceed the 16 MiB row cap.

## [2.0.3] - 2026-09-23

### Fixed

- **The build-time N+1 analyzer reads past lifetimes, loop labels and wrapped calls.** Its lexer took every `'` for a char literal running to the next apostrophe, so a lifetime or label (`DayScope<'_>`, `'outer:`) blanked the code after it up to an apostrophe in a later comment: the queries in between were never checked, and a pure builder could take its caller's body and read as query-executing. A quote now opens a literal only as `'x'` or an escape. An exec call whose argument list wraps onto the next line (`conn.fetch_all(` then the arguments) was invisible, so helpers written that way never counted as query-executing; the arguments are now read across lines before batching and loop dependence are judged.
- **Iterator loops no longer depend on formatting.** A `.map`, `.filter_map` or `.flat_map` on a chain begun by `.iter()`, `.iter_mut()` or `.into_iter()`, with no terminal (`.collect()`, `.next()`, `.find(..)`) since, is a loop across lines and adaptors, and a one-line closure body (`join_all(ids.iter().map(|id| load(conn, *id)))`) is a loop scope bounded by its call, so an id list built inline for one batched query stays clean. A closure-free `.map(fn)` no longer arms a phantom loop that adopted the next unrelated `{`, a later function's signature included.
- **The paced-loop exemption requires waiting on the loop's own path.** A bare `loop` counts as paced only with a directly awaited `.tick()` or `sleep(..)`, or a `select!` whose arms are all `_` with one timer, on the loop body's top level. A sleep in a branch (`None => sleep(..).await`), a `select!` arm that binds data, or a `.tick(` beside an unrelated `.await` no longer exempts every query in the loop. Builds that run the check report more real N+1 sites; across 30 source trees the only diagnostics that disappear are proven false positives.
- **`qail migrate apply` verifies array columns by element type.** `information_schema` reports an array column as `data_type = 'ARRAY'` with the element type in `udt_name` (`_uuid`, `_int4`), so post-apply verification compared an expected `UUID[]` against `ARRAY` and failed the apply. Array columns now match on element type (any number of dimensions); scalar-vs-array and element mismatches still fail, and the drift error names an array as `text[]`.
- **`qail init` links the configuration docs.** The generated config header pointed at `/docs/config`, a 404; it now links `/docs/features/configuration`.

### Security
