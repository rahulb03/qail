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
