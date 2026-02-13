//! B2/B3/D7/C: DSL, preview and schema-text coverage for JSONPath operators,
//! range/network/bitwise operators, named/VARIADIC call arguments and
//! PostgreSQL 18 temporal keys.

use qail_core::ast::*;
use qail_core::migrate::{parse_qail, to_qail_string};
use qail_core::parse;
use qail_core::transpiler::{ToSql, ToSqlParameterized};

fn first_op(dsl: &str) -> Operator {
    let cmd = parse(dsl).unwrap_or_else(|err| panic!("{dsl}: {err}"));
    cmd.cages
        .iter()
        .find(|cage| matches!(cage.kind, CageKind::Filter))
        .and_then(|cage| cage.conditions.first())
        .map(|cond| cond.op)
        .unwrap_or_else(|| panic!("{dsl}: no filter condition"))
}

#[test]
fn b2_dsl_jsonpath_exists_is_distinct_from_text_search() {
    let dsl = "get docs fields id where payload @? '$.a'";
    let cmd = parse(dsl).unwrap_or_else(|err| panic!("{dsl}: {err}"));
    let sql = cmd.to_sql();
    println!("{dsl} -> {sql}");
    assert!(sql.contains("@?"), "{sql}");
    assert!(!sql.contains("to_tsvector"), "{sql}");
}

#[test]
fn b2_dsl_jsonpath_match_is_distinct_from_text_search() {
    let dsl = "get docs fields id where payload jsonpath_match '$.a == 1'";
    let cmd = parse(dsl).unwrap_or_else(|err| panic!("{dsl}: {err}"));
    let sql = cmd.to_sql();
    println!("{dsl} -> {sql}");
    assert!(sql.contains("@@"), "{sql}");
    assert!(!sql.contains("to_tsvector"), "{sql}");
}

#[test]
fn b2_at_at_keeps_text_search_meaning() {
    assert_eq!(
        first_op("get docs fields id where tsv @@ \"rust\""),
        Operator::TextSearch
    );
    let sql = parse("get docs fields id where body @@ 'fast ferry'")
        .unwrap()
        .to_sql();
    assert!(sql.contains("to_tsvector('english'"), "{sql}");
}

#[test]
fn b3_dsl_parses_range_and_network_operators() {
    for (dsl, symbol) in [
        ("get t fields id where during -|- '[1,2)'", "-|-"),
        ("get t fields id where during << '[5,6)'", "<<"),
        ("get t fields id where during >> '[5,6)'", ">>"),
        ("get t fields id where during &< '[5,6)'", "&<"),
        ("get t fields id where during &> '[5,6)'", "&>"),
        ("get t fields id where ip <<= '10.0.0.0/8'", "<<="),
        ("get t fields id where net >>= '10.1.2.3'", ">>="),
    ] {
        let cmd = parse(dsl).unwrap_or_else(|err| panic!("{dsl}: {err}"));
        let sql = cmd.to_sql();
        println!("{dsl} -> {sql}");
        assert!(sql.contains(&format!(" {symbol} ")), "{dsl}: {sql}");
    }
}

#[test]
fn d7_dsl_parses_named_and_variadic_arguments() {
    let dsl = "get t fields calculate(amount, digits => 2) as v";
    let cmd = parse(dsl).unwrap_or_else(|err| panic!("{dsl}: {err}"));
    let sql = cmd.to_sql();
    println!("{dsl} -> {sql}");
    assert!(sql.contains("digits => 2"), "{sql}");

    let dsl = "get t fields concat_ws(',', variadic names) as v";
    let cmd = parse(dsl).unwrap_or_else(|err| panic!("{dsl}: {err}"));
    let sql = cmd.to_sql();
    println!("{dsl} -> {sql}");
    assert!(sql.contains("VARIADIC"), "{sql}");
}

#[test]
fn c_schema_text_round_trips_temporal_keys() {
    let text = "# QAIL Schema\n\n\
table room_bookings {\n  room_id INT not_null\n  during TSTZRANGE not_null\n  primary_key (room_id, during without_overlaps) constraint room_bookings_pkey\n}\n\n\
table room_cleanings {\n  room_id INT not_null\n  during TSTZRANGE not_null\n  foreign_key (room_id, period during) references room_bookings(room_id, period during) constraint room_cleanings_fk\n}\n\n";
    let schema = parse_qail(text).unwrap_or_else(|err| panic!("temporal schema text: {err}"));
    assert_eq!(to_qail_string(&schema), text);
}

#[test]
fn c_returning_with_aliases_is_typed() {
    let cmd = Qail::set("orders")
        .set_value("status", "paid")
        .returning(["o.status", "n.status"])
        .returning_aliases(Some("o"), Some("n"));
    let sql = cmd.to_sql_parameterized().sql;
    println!("typed RETURNING WITH -> {sql}");
    assert_eq!(
        sql,
        "UPDATE orders SET status = 'paid' RETURNING WITH (OLD AS o, NEW AS n) o.status, n.status"
    );

    let insert = Qail::add("orders")
        .set_value("status", "new")
        .returning(["n.status"])
        .returning_aliases(None, Some("n"));
    assert!(
        insert
            .to_sql()
            .ends_with("RETURNING WITH (NEW AS n) n.status"),
        "{}",
        insert.to_sql()
    );
    assert_eq!(
        Qail::set("t")
            .returning_aliases(None, None)
            .returning_aliases,
        None
    );
}

// ── Serialization, sanitizer and normalizer coverage ────────────────────

#[test]
fn ast_payloads_without_the_added_fields_still_decode() {
    let json = serde_json::to_value(Qail::get("orders").columns(["id"])).unwrap();
    let object = json.as_object().unwrap();
    assert!(!object.contains_key("from_source"));
    assert!(!object.contains_key("returning_aliases"));
    let decoded: Qail = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.from_source, None);

    let fk: TableConstraint = serde_json::from_str(
        r#"{"ForeignKey":{"name":null,"columns":["a"],"ref_table":"t","ref_columns":["b"]}}"#,
    )
    .unwrap();
    assert!(matches!(
        fk,
        TableConstraint::ForeignKey { period: false, .. }
    ));
}

#[test]
fn both_wires_keep_from_source() {
    let cmd = Qail::get("o")
        .from_source(
            FromSource::subquery(Qail::get("orders").columns(["id"]), "o").column_aliases(["k"]),
        )
        .columns(["k"]);
    let bytes = qail_core::wire::encode_cmd_binary(&cmd).unwrap();
    assert_eq!(qail_core::wire::decode_cmd_binary(&bytes).unwrap(), cmd);

    // Text v1 has no FROM-source syntax (`get o` would read a table named o),
    // so the text wire must use its exact v2 form.
    let text = qail_core::wire::encode_cmd_text(&cmd);
    assert!(text.starts_with("QAIL-CMD/2"), "{text}");
    assert_eq!(qail_core::wire::decode_cmd_text(&text).unwrap(), cmd);
}

#[test]
fn sanitizer_walks_from_source_and_function_args() {
    let ok = Qail::get("g")
        .from_source(FromSource::function(
            "generate_series",
            [Expr::Literal(Value::Int(1)), Expr::Literal(Value::Int(3))],
            "g",
        ))
        .columns(["g"]);
    qail_core::sanitize::validate_ast(&ok).unwrap();

    let bad_inner = Qail::get("o").from_source(FromSource::subquery(
        Qail::get("orders; drop table x").columns(["id"]),
        "o",
    ));
    assert!(qail_core::sanitize::validate_ast(&bad_inner).is_err());

    let mismatch = {
        let mut cmd = Qail::get("o").from_source(FromSource::subquery(Qail::get("orders"), "o"));
        cmd.table = "orders".into();
        cmd
    };
    assert!(qail_core::sanitize::validate_ast(&mismatch).is_err());

    let misplaced = Qail::get("t").columns_expr(vec![Expr::FunctionArg {
        name: Some("a".into()),
        variadic: false,
        value: Box::new(Expr::Named("x".into())),
    }]);
    assert!(qail_core::sanitize::validate_ast(&misplaced).is_err());

    let bad_order = Qail::get("t").columns_expr(vec![Expr::FunctionCall {
        name: "f".into(),
        args: vec![
            Expr::FunctionArg {
                name: None,
                variadic: true,
                value: Box::new(Expr::Named("x".into())),
            },
            Expr::Named("y".into()),
        ],
        alias: None,
    }]);
    assert!(qail_core::sanitize::validate_ast(&bad_order).is_err());
}

#[test]
fn normalizer_keeps_text_search_and_jsonpath_match_apart() {
    let cmd = Qail::get("docs")
        .columns(["id"])
        .filter("body", Operator::TextSearch, "x")
        .filter("body", Operator::JsonPathMatch, "x");
    let normalized = qail_core::optimizer::normalize_select(&cmd).unwrap();
    let cleaned = qail_core::optimizer::cleanup_select(&normalized).to_qail();
    let ops: Vec<Operator> = cleaned
        .cages
        .iter()
        .flat_map(|cage| cage.conditions.iter().map(|c| c.op))
        .collect();
    assert!(ops.contains(&Operator::TextSearch), "{ops:?}");
    assert!(ops.contains(&Operator::JsonPathMatch), "{ops:?}");

    // Typed FROM sources and RETURNING aliases skip the normalizers instead of being dropped.
    let from = Qail::get("o").from_source(FromSource::subquery(Qail::get("orders"), "o"));
    assert!(qail_core::optimizer::normalize_select(&from).is_err());
