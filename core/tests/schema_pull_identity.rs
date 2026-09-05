//! Schema metadata that `qail pull` reads must survive schema text, the
//! migration model, and both DDL renderers (SQL preview and native encoder
//! share the fragment helpers tested here).
//!
//! Covers gaps.md A5, D11, D12, D13, D14, E12, F12.

use qail_core::ast::{
    Action, ColumnGeneration, Constraint, Expr, FunctionDef, FunctionOptions, IdentityOptions,
    IndexDef, Qail, TriggerDef, TriggerEvent, TriggerTiming,
};
use qail_core::migrate::{
    Column, ColumnType, Generated, Index, Schema, Sequence, Table, diff_schemas_checked,
    parse_qail, schema_to_commands, to_qail_string,
};
use qail_core::transpiler::ToSql;

const PULLED: &str = r#"# QAIL Schema

sequence owner_seq { start 500 increment 1 minvalue 1 maxvalue 9223372036854775807 cache 5 owned_by owner_t.id }
sequence seq_custom { as integer start 10 increment 3 minvalue 1 maxvalue 1000 cache 20 cycle }

table gen_t {
  id INT primary_key
  a INT not_null
  v INT generated_virtual((a * 2))
  s INT generated_stored((a + 1))
}

table ident_t {
  id BIGINT primary_key generated_by_default_identity(start 100 increment 5 minvalue 50 maxvalue 100000 cache 10 cycle)
  n INT not_null generated_identity
  name TEXT collate "C"
  label VARCHAR(20) collate "POSIX"
}

table owner_t {
  id INT primary_key default nextval('owner_seq'::regclass)
}

table types_t {
  id INT primary_key
  j JSON
  jb JSONB
  r REAL
  d DOUBLE PRECISION
  c CHARACTER(3)
  ts3 TIMESTAMP(3)
  tstz0 TIMESTAMPTZ(0)
  t2 TIME(2)
  ttz TIMETZ
  b BIT(8)
  vb VARBIT(16)
  arr VARCHAR(20)[]
  iv INTERVAL DAY TO SECOND(3)
}

table trig_t {
  id INT primary_key
  val INT
}

index idx_fill on types_t (id) with (fillfactor=70)
function f_over(x int4) returns integer language SQL immutable strict parallel safe $$
SELECT x + 1
$$

function f_secure() returns integer language PLPGSQL stable security_definer leakproof parallel restricted cost 50 set "search_path TO 'public', 'pg_temp'" $$
BEGIN RETURN 1; END
$$

function f_rows() returns SETOF integer language SQL rows 42 $$
SELECT 1
$$

trigger trig_stmt on trig_t after insert for_each_statement execute trg_fn
trigger trig_transition on trig_t after update for_each_statement old_table old_rows new_table new_rows execute trg_fn
trigger trig_when on trig_t before update of val execute trg_fn when (old.val IS DISTINCT FROM new.val)
"#;

fn column<'a>(schema: &'a Schema, table: &str, name: &str) -> &'a Column {
    schema.tables[table]
        .columns
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("{table}.{name}"))
}

#[test]
fn pulled_schema_text_parses_into_the_full_model() {
    let schema = parse_qail(PULLED).expect("pulled text parses");

    // A5: virtual stays virtual.
    assert!(matches!(
        &column(&schema, "gen_t", "v").generated,
        Some(Generated::AlwaysVirtual(expr)) if expr == "(a * 2)"
    ));
    assert!(matches!(
        &column(&schema, "gen_t", "s").generated,
        Some(Generated::AlwaysStored(expr)) if expr == "(a + 1)"
    ));

    // D11: distinct types keep their identity.
    let ty = |name: &str| column(&schema, "types_t", name).data_type.to_pg_type();
    assert_eq!(ty("j"), "JSON");
    assert_eq!(ty("jb"), "JSONB");
    assert_eq!(ty("r"), "REAL");
    assert_eq!(ty("d"), "DOUBLE PRECISION");
    assert_eq!(ty("c"), "CHARACTER(3)");
    assert_eq!(ty("ts3"), "TIMESTAMP(3)");
    assert_eq!(ty("tstz0"), "TIMESTAMPTZ(0)");
    assert_eq!(ty("t2"), "TIME(2)");
    assert_eq!(ty("ttz"), "TIMETZ");
    assert_eq!(ty("b"), "BIT(8)");
    assert_eq!(ty("vb"), "VARBIT(16)");
    assert_eq!(ty("arr"), "VARCHAR(20)[]");
    assert_eq!(ty("iv"), "INTERVAL DAY TO SECOND(3)");

    // D14: identity options and collation.
    let id = column(&schema, "ident_t", "id");
    assert!(matches!(id.generated, Some(Generated::ByDefaultIdentity)));
    assert_eq!(
        id.identity_options,
        IdentityOptions {
            start: Some(100),
            increment: Some(5),
            min_value: Some(50),
            max_value: Some(100_000),
            cache: Some(10),
            cycle: true,
        }
    );
    assert!(column(&schema, "ident_t", "n").identity_options.is_empty());
    assert_eq!(
        column(&schema, "ident_t", "name").collation.as_deref(),
        Some("C")
    );
    assert_eq!(
        column(&schema, "ident_t", "label").collation.as_deref(),
        Some("POSIX")
    );

    // D13: index storage parameters.
    assert_eq!(schema.indexes[0].storage_params, vec!["fillfactor=70"]);

    // F12: sequence type, cache, cycle, ownership.
    let seq = schema
        .sequences
        .iter()
        .find(|s| s.name == "seq_custom")
        .unwrap();
    assert_eq!(seq.data_type.as_deref(), Some("integer"));
    assert_eq!(seq.cache, Some(20));
    assert!(seq.cycle);
    let owned = schema
        .sequences
        .iter()
        .find(|s| s.name == "owner_seq")
        .unwrap();
    assert_eq!(owned.owned_by.as_deref(), Some("owner_t.id"));

    // D12: execution properties.
    let f_over = &schema.functions[0];
    assert_eq!(f_over.volatility.as_deref(), Some("immutable"));
    assert!(f_over.options.strict);
    assert_eq!(f_over.options.parallel.as_deref(), Some("safe"));
    let f_secure = &schema.functions[1];
    assert_eq!(f_secure.returns, "integer");
    assert!(f_secure.options.security_definer && f_secure.options.leakproof);
    assert_eq!(f_secure.options.parallel.as_deref(), Some("restricted"));
    assert_eq!(f_secure.options.cost.as_deref(), Some("50"));
    assert_eq!(
        f_secure.options.config,
        vec!["search_path TO 'public', 'pg_temp'"]
    );
    let f_rows = &schema.functions[2];
    assert_eq!(f_rows.returns, "SETOF integer");
    assert_eq!(f_rows.options.rows.as_deref(), Some("42"));

    // E12: orientation, transition tables, WHEN.
    let stmt = &schema.triggers[0];
    assert!(!stmt.for_each_row);
    let transition = &schema.triggers[1];
    assert!(!transition.for_each_row);
    assert_eq!(transition.old_table.as_deref(), Some("old_rows"));
    assert_eq!(transition.new_table.as_deref(), Some("new_rows"));
    let when = &schema.triggers[2];
    assert!(when.for_each_row);
    assert_eq!(
        when.condition.as_deref(),
        Some("old.val IS DISTINCT FROM new.val")
    );
}

#[test]
fn pulled_schema_text_round_trips_byte_for_byte() {
    let schema = parse_qail(PULLED).expect("pulled text parses");
    let emitted = to_qail_string(&schema);
    let reparsed = parse_qail(&emitted).expect("emitted text parses");
    assert_eq!(to_qail_string(&reparsed), emitted);
    for line in PULLED.lines().filter(|l| {
        l.starts_with("  ")
            || l.starts_with("sequence ")
            || l.starts_with("index ")
            || l.starts_with("function ")
            || l.starts_with("trigger ")
    }) {
        assert!(emitted.lines().any(|e| e == line), "lost line: {line}");
    }
}

#[test]
fn schema_commands_carry_every_property_into_ddl() {
    let schema = parse_qail(PULLED).expect("pulled text parses");
    let sql = schema_to_commands(&schema)
        .iter()
        .map(|cmd| cmd.to_sql())
        .collect::<Vec<_>>()
        .join(";\n");
    for expected in [
        "    v INT GENERATED ALWAYS AS ((a * 2)),",
        "GENERATED ALWAYS AS ((a + 1)) STORED",
        "GENERATED BY DEFAULT AS IDENTITY (START WITH 100 INCREMENT BY 5 MINVALUE 50 MAXVALUE 100000 CACHE 10 CYCLE)",
        "GENERATED ALWAYS AS IDENTITY",
        "name TEXT COLLATE \"C\"",
