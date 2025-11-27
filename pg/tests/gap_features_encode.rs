//! Native encoder coverage for B2/B3 operators, D6 FROM sources, D7 call
//! arguments, RETURNING WITH aliases and temporal key DDL.

use qail_core::ast::*;
use qail_core::transpiler::ToSql;
use qail_pg::protocol::AstEncoder;

fn native(cmd: &Qail) -> (String, Vec<Option<Vec<u8>>>) {
    AstEncoder::encode_cmd_sql(cmd).unwrap_or_else(|err| panic!("{cmd:?}: {err}"))
}

fn native_err(cmd: &Qail) -> String {
    match AstEncoder::encode_cmd_sql(cmd) {
        Ok((sql, _)) => panic!("expected an encode error, got {sql}"),
        Err(err) => err.to_string(),
    }
}

fn param_text(params: &[Option<Vec<u8>>], i: usize) -> String {
    String::from_utf8(params[i].clone().expect("non-null param")).expect("utf8 param")
}

fn call(name: &str, args: Vec<Expr>) -> Expr {
    Expr::FunctionCall {
        name: name.to_string(),
        args,
        alias: None,
    }
}

fn named(name: &str, value: Expr) -> Expr {
    Expr::FunctionArg {
        name: Some(name.to_string()),
        variadic: false,
        value: Box::new(value),
    }
}

fn variadic(value: Expr) -> Expr {
    Expr::FunctionArg {
        name: None,
        variadic: true,
        value: Box::new(value),
    }
}

// ── B2 ──────────────────────────────────────────────────────────────────

#[test]
fn b2_native_jsonpath_exists_from_dsl() {
    let cmd = qail_core::parse("get docs fields id where payload @? '$.a'").expect("parse");
    let (sql, params) = native(&cmd);
    println!("native: {sql}");
    assert_eq!(
        sql,
        "SELECT id FROM docs WHERE payload @? CAST($1 AS jsonpath)"
    );
    assert_eq!(param_text(&params, 0), "$.a");
}

#[test]
fn b2_native_jsonpath_match_is_not_text_search() {
    let cmd =
        Qail::get("docs")
            .columns(["id"])
            .filter("payload", Operator::JsonPathMatch, "$.a == 1");
    let (sql, params) = native(&cmd);
    assert_eq!(
        sql,
        "SELECT id FROM docs WHERE payload @@ CAST($1 AS jsonpath)"
    );
    assert_eq!(param_text(&params, 0), "$.a == 1");

    let text_search =
        Qail::get("docs")
            .columns(["id"])
            .filter("body", Operator::TextSearch, "ferry");
    let (sql, _) = native(&text_search);
    assert!(sql.contains("to_tsvector('english'"), "{sql}");
}

#[test]
fn b2_native_projected_jsonpath_binary_casts_right_operand() {
    let cmd = Qail::get("docs").columns_expr(vec![Expr::Binary {
        left: Box::new(Expr::Named("payload".into())),
        op: BinaryOp::JsonPathMatch,
        right: Box::new(Expr::Literal(Value::String("$.a > 1".into()))),
        alias: Some("hit".into()),
    }]);
    let (sql, _) = native(&cmd);
    assert_eq!(
        sql,
        "SELECT (payload @@ CAST('$.a > 1' AS jsonpath)) AS hit FROM docs"
    );
    assert_eq!(
        cmd.to_sql(),
        "SELECT (payload @@ CAST('$.a > 1' AS jsonpath)) AS hit FROM docs"
    );
}

// ── B3 ──────────────────────────────────────────────────────────────────

#[test]
fn b3_native_range_and_network_predicates_bind_values() {
    for (op, symbol) in [
        (Operator::Adjacent, "-|-"),
        (Operator::StrictlyLeft, "<<"),
        (Operator::StrictlyRight, ">>"),
        (Operator::NotExtendsRight, "&<"),
        (Operator::NotExtendsLeft, "&>"),
        (Operator::SubnetOrEqual, "<<="),
        (Operator::SupernetOrEqual, ">>="),
    ] {
        let cmd = Qail::get("t").columns(["id"]).filter("v", op, "x");
        let (sql, params) = native(&cmd);
        assert_eq!(sql, format!("SELECT id FROM t WHERE v {symbol} $1"));
        assert_eq!(params.len(), 1);
        assert_eq!(
            cmd.to_sql(),
            format!("SELECT id FROM t WHERE v {symbol} 'x'")
        );
    }
}

#[test]
fn b3_native_bitwise_binary_ops() {
    for (op, symbol) in [
        (BinaryOp::BitAnd, "&"),
        (BinaryOp::BitOr, "|"),
        (BinaryOp::BitXor, "#"),
        (BinaryOp::ShiftLeft, "<<"),
        (BinaryOp::ShiftRight, ">>"),
    ] {
        let cmd = Qail::get("t").columns_expr(vec![Expr::Binary {
            left: Box::new(Expr::Named("flags".into())),
            op,
            right: Box::new(Expr::Literal(Value::Int(4))),
            alias: Some("v".into()),
        }]);
        let (sql, _) = native(&cmd);
        assert_eq!(sql, format!("SELECT (flags {symbol} 4) AS v FROM t"));
        assert_eq!(
            cmd.to_sql(),
            format!("SELECT (flags {symbol} 4) AS v FROM t")
        );
    }
}

// ── D6 ──────────────────────────────────────────────────────────────────

