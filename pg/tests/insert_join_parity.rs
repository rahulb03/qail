//! Transpiler preview and native encoder agree on INSERT targets, UPDATE
//! targets, and JOIN ON string values.
//!
//! The offline tests compare `to_sql()` with `AstEncoder::encode_cmd_sql`.
//! The ignored live test runs both forms against TEMP tables:
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test insert_join_parity -- --ignored --nocapture

use qail_core::ast::{Condition, Expr, Operator, Qail, Value};
use qail_core::transpiler::ToSql;
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgDriver, PgResult};

fn native(cmd: &Qail) -> (String, Vec<Option<Vec<u8>>>) {
    AstEncoder::encode_cmd_sql(cmd).expect("native encode")
}

fn bind(text: &str) -> Option<Vec<u8>> {
    Some(text.as_bytes().to_vec())
}

fn join_eq(left: &str, value: Value) -> Condition {
    Condition {
        left: Expr::Named(left.to_string()),
        op: Operator::Eq,
        value,
        is_array_unnest: false,
    }
}

fn named_payload_insert(table: &str) -> Qail {
    Qail::add(table).set_value("status", "paid")
}

fn status_join(table: &str, items: &str, value: Value) -> Qail {
    Qail::get(format!("{table} o"))
        .columns(["o.id", "i.id"])
        .left_join_conds(format!("{items} i"), vec![join_eq("i.status", value)])
}

#[test]
fn named_payload_insert_previews_its_target_columns() {
    let cmd = named_payload_insert("orders");

    let (sql, params) = native(&cmd);
    assert_eq!(sql, "INSERT INTO orders (status) VALUES ($1)");
    assert_eq!(params, vec![bind("paid")]);

    let preview = cmd.to_sql();
    assert!(
        preview.starts_with("INSERT INTO orders (status) VALUES ('paid')"),
        "{preview}"
    );
}

#[test]
fn insert_preview_reads_the_payload_cage_not_the_first_cage() {
    let cmd = Qail::add("orders")
        .columns(["status"])
        .filter("id", Operator::Eq, 99)
        .set_value("status", "paid");

    let (sql, params) = native(&cmd);
    assert_eq!(sql, "INSERT INTO orders (status) VALUES ($1)");
    assert_eq!(params, vec![bind("paid")]);

    let preview = cmd.to_sql();
    assert!(
        preview.starts_with("INSERT INTO orders (status) VALUES ('paid')"),
        "{preview}"
    );
    assert!(!preview.contains("99"), "{preview}");
}

#[test]
fn positional_insert_pairs_explicit_columns_in_both_paths() {
    let cmd = Qail::add("orders")
        .columns(["note", "status"])
        .values([Value::String("n1".into()), Value::String("paid".into())]);

    let (sql, params) = native(&cmd);
    assert_eq!(sql, "INSERT INTO orders (note, status) VALUES ($1, $2)");
    assert_eq!(params, vec![bind("n1"), bind("paid")]);

    let preview = cmd.to_sql();
    assert!(
        preview.starts_with("INSERT INTO orders (note, status) VALUES ('n1', 'paid')"),
        "{preview}"
    );
}

#[test]
fn insert_preview_rejects_shapes_the_native_encoder_rejects() {
    let mixed = Qail::add("orders")
        .values([Value::String("n1".into())])
        .set_value("status", "paid");
    assert!(AstEncoder::encode_cmd_sql(&mixed).is_err());
    assert!(mixed.to_sql().contains("/* ERROR:"), "{}", mixed.to_sql());

    let count_mismatch = Qail::add("orders")
        .columns(["note", "status"])
        .set_value("status", "paid");
    assert!(AstEncoder::encode_cmd_sql(&count_mismatch).is_err());
    assert!(
        count_mismatch.to_sql().contains("/* ERROR:"),
        "{}",
        count_mismatch.to_sql()
    );

    let duplicate = Qail::add("orders")
        .set_value("status", "paid")
        .set_value("STATUS", "open");
    assert!(AstEncoder::encode_cmd_sql(&duplicate).is_err());
    assert!(
        duplicate.to_sql().contains("/* ERROR:"),
        "{}",
        duplicate.to_sql()
    );
}

#[test]
fn named_payload_out_of_column_list_order_is_rejected() {
    let insert = Qail::add("orders")
        .columns(["a", "b"])
        .set_value("b", "for-b")
        .set_value("a", "for-a");
    let error = AstEncoder::encode_cmd_sql(&insert).unwrap_err().to_string();
    assert!(error.contains("does not match column list"), "{error}");
    assert!(insert.to_sql().contains("/* ERROR"), "{}", insert.to_sql());

    let update = Qail::set("orders")
        .columns(["a", "b"])
        .set_value("b", "for-b")
        .set_value("a", "for-a")
        .filter("id", Operator::Eq, 1);
    assert!(AstEncoder::encode_cmd_sql(&update).is_err());
    assert!(update.to_sql().contains("/* ERROR"), "{}", update.to_sql());

    let ordered = Qail::add("orders")
        .columns(["a", "b"])
        .set_value("a", "for-a")
        .set_value("b", "for-b");
    let (sql, params) = native(&ordered);
    assert_eq!(sql, "INSERT INTO orders (a, b) VALUES ($1, $2)");
    assert_eq!(params, vec![bind("for-a"), bind("for-b")]);
}

#[test]
fn positional_update_previews_the_explicit_target_column() {
    let cmd = Qail::set("orders")
        .columns(["status"])
        .values([Value::String("paid".into())])
        .filter("id", Operator::Eq, 7);

    let (sql, params) = native(&cmd);
    assert_eq!(sql, "UPDATE orders SET status = $1 WHERE id = $2");
    assert_eq!(params, vec![bind("paid"), bind("7")]);

    assert_eq!(
        cmd.to_sql(),
        "UPDATE orders SET status = 'paid' WHERE id = 7"
    );
}

#[test]
fn text_update_without_fields_clause_assigns_its_payload_columns() {
    // The parser leaves a lone `*` in `columns`; it is not a target list.
    let cmd =
        qail_core::parser::parse("set users values verified = true where id = 1").expect("parse");

    let (sql, params) = native(&cmd);
    assert_eq!(sql, "UPDATE users SET verified = $1 WHERE id = $2");
    assert_eq!(params.len(), 2);

    assert_eq!(
        cmd.to_sql(),
        "UPDATE users SET verified = true WHERE id = 1"
    );
}

#[test]
fn join_dotted_string_binds_as_a_literal() {
    let cmd = status_join("orders", "items", Value::String("red.blue".into()));

    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "SELECT o.id, i.id FROM orders o LEFT JOIN items i ON i.status = $1"
    );
    assert_eq!(params, vec![bind("red.blue")]);

    let preview = cmd.to_sql();
    assert!(preview.contains("ON i.status = 'red.blue'"), "{preview}");
}

#[test]
fn join_jsonpath_string_binds_as_a_literal() {
    let cmd = status_join("orders", "items", Value::String("$.a".into()));

    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "SELECT o.id, i.id FROM orders o LEFT JOIN items i ON i.status = $1"
    );
    assert_eq!(params, vec![bind("$.a")]);
}

#[test]
fn join_column_value_stays_an_identifier() {
    let cmd = status_join("orders", "items", Value::Column("o.status".into()));

    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "SELECT o.id, i.id FROM orders o LEFT JOIN items i ON i.status = o.status"
    );
    assert!(params.is_empty());
}

#[test]
fn join_and_where_parameters_number_in_sql_order() {
    let cmd = Qail::get("orders o")
        .columns(["o.id"])
        .left_join_conds(
            "items i",
            vec![
