//! Offline regressions for write-command gaps: WITH on writes and
//! data-modifying CTE bodies (E3), targetless DO NOTHING preview (E9),
//! native action parity (A7), Unicode identifier atoms (D9), and UPDATE
//! subscript/field assignment targets (D15).

use qail_core::ast::{Condition, Expr, Operator, Qail, Value};
use qail_core::transpiler::ToSql;
use qail_pg::protocol::AstEncoder;

fn native(cmd: &Qail) -> (String, Vec<Option<Vec<u8>>>) {
    AstEncoder::encode_cmd_sql(cmd).expect("native encode")
}

fn native_err(cmd: &Qail) -> String {
    AstEncoder::encode_cmd_sql(cmd)
        .expect_err("native encode must reject")
        .to_string()
}

fn text_params(params: &[Option<Vec<u8>>]) -> Vec<String> {
    params
        .iter()
        .map(|p| String::from_utf8(p.clone().expect("non-null param")).expect("utf8 param"))
        .collect()
}

fn pending_items() -> Qail {
    Qail::get("items").columns(["id"]).eq("status", "pending")
}

// ── E3: WITH on INSERT / UPDATE / DELETE ────────────────────────────

#[test]
fn insert_select_keeps_with_prefix() {
    let mut cmd = Qail::add("orders")
        .columns(["id"])
        .with("chosen", pending_items());
    cmd.source_query = Some(Box::new(Qail::get("chosen").columns(["id"])));

    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "WITH chosen(id) AS (SELECT id FROM items WHERE status = $1) \
         INSERT INTO orders (id) SELECT id FROM chosen"
    );
    assert_eq!(text_params(&params), ["pending"]);

    let preview = cmd.to_sql();
    assert!(
        preview.starts_with("WITH \"chosen\"(\"id\") AS (SELECT")
            || preview.starts_with("WITH chosen(id) AS (SELECT"),
        "{preview}"
    );
    assert!(preview.contains("INSERT INTO"), "{preview}");
}

#[test]
fn update_from_keeps_with_prefix_and_param_order() {
    let cmd = Qail::set("orders")
        .set_value("status", "picked")
        .update_from(["chosen"])
        .filter_cond(Condition {
            left: Expr::Named("orders.id".into()),
            op: Operator::Eq,
            value: Value::Column("chosen.id".into()),
            is_array_unnest: false,
        })
        .with("chosen", pending_items());

    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "WITH chosen(id) AS (SELECT id FROM items WHERE status = $1) \
         UPDATE orders SET status = $2 FROM chosen WHERE orders.id = chosen.id"
    );
    assert_eq!(text_params(&params), ["pending", "picked"]);

    let preview = cmd.to_sql();
    assert!(preview.starts_with("WITH "), "{preview}");
    assert!(preview.contains(" UPDATE "), "{preview}");
}

#[test]
fn delete_using_keeps_with_prefix() {
    let cmd = Qail::del("orders")
        .delete_using(["chosen"])
        .filter_cond(Condition {
            left: Expr::Named("orders.id".into()),
            op: Operator::Eq,
            value: Value::Column("chosen.id".into()),
            is_array_unnest: false,
        })
        .with("chosen", pending_items());

    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "WITH chosen(id) AS (SELECT id FROM items WHERE status = $1) \
         DELETE FROM orders USING chosen WHERE orders.id = chosen.id"
