//! Live PostgreSQL checks for JSONPath and range/network/bitwise operators,
//! typed FROM sources, named/VARIADIC call arguments (any PostgreSQL 16+,
//! TEMP tables only) and RETURNING WITH aliases (PostgreSQL 18).
//!
//! Default local target:
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test gap_features_live -- --ignored --nocapture

use qail_core::ast::*;
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgDriver, PgResult};

fn database_url() -> String {
    std::env::var("QAIL_TEST_DB_URL").unwrap_or_else(|_| {
        "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
    })
}

async fn seeded() -> PgResult<PgDriver> {
    let mut driver = PgDriver::connect_url(&database_url()).await?;
    driver
        .execute_simple(
            r#"
            CREATE TEMP TABLE gap_docs (
                id int, payload jsonb, body text, during int4range, net inet, flags int
            );
            INSERT INTO gap_docs VALUES
                (1, '{"a": 1}', 'fast ferry', '[1,5)', '10.1.2.3', 5),
                (2, '{"a": 2}', 'slow boat', '[5,9)', '192.168.1.1', 2),
                (3, '{"b": 1}', 'fast boat', '[20,30)', '10.9.9.9', 12);
            "#,
        )
        .await?;
    Ok(driver)
}

async fn ids(driver: &mut PgDriver, cmd: &Qail) -> PgResult<Vec<i32>> {
    let (sql, _) = AstEncoder::encode_cmd_sql(cmd).expect("encode");
    println!("{sql}");
    let mut ids: Vec<i32> = driver
        .fetch_all(cmd)
        .await?
        .iter()
        .map(|row| row.get_i32(0).expect("id"))
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

fn docs() -> Qail {
    Qail::get("gap_docs").columns(["id"])
}

#[tokio::test]
#[ignore = "Requires PostgreSQL at QAIL_TEST_DB_URL"]
async fn live_jsonpath_operators_are_not_text_search() -> PgResult<()> {
    let mut driver = seeded().await?;

    let exists = docs().filter("payload", Operator::JsonPathExists, "$.a");
    assert_eq!(ids(&mut driver, &exists).await?, vec![1, 2]);

    let matched = docs().filter("payload", Operator::JsonPathMatch, "$.a == 1");
    assert_eq!(ids(&mut driver, &matched).await?, vec![1]);

    let from_dsl = qail_core::parse("get gap_docs fields id where payload @? '$.b'").unwrap();
    assert_eq!(ids(&mut driver, &from_dsl).await?, vec![3]);

    // Bare `@@` keeps full-text search.
    let text_search = docs().filter("body", Operator::TextSearch, "fast");
    assert_eq!(ids(&mut driver, &text_search).await?, vec![1, 3]);

    // JSONPath `@@` against text is a type error, not a silent text search.
    let wrong_type = docs().filter("body", Operator::JsonPathMatch, "$.a == 1");
    let Err(err) = driver.fetch_all(&wrong_type).await else {
        panic!("text @@ jsonpath has no operator");
    };
    println!("text @@ jsonpath -> {err}");
    assert!(err.to_string().contains("operator does not exist"), "{err}");
    Ok(())
}

#[tokio::test]
#[ignore = "Requires PostgreSQL at QAIL_TEST_DB_URL"]
async fn live_range_network_and_bitwise_operators() -> PgResult<()> {
    let mut driver = seeded().await?;

    let adjacent = docs().filter("during", Operator::Adjacent, "[9,12)");
    assert_eq!(ids(&mut driver, &adjacent).await?, vec![2]);
    let left = docs().filter("during", Operator::StrictlyLeft, "[10,12)");
    assert_eq!(ids(&mut driver, &left).await?, vec![1, 2]);
    let right = docs().filter("during", Operator::StrictlyRight, "[10,12)");
    assert_eq!(ids(&mut driver, &right).await?, vec![3]);
    let not_right = docs().filter("during", Operator::NotExtendsRight, "[0,6)");
    assert_eq!(ids(&mut driver, &not_right).await?, vec![1]);
    let not_left = docs().filter("during", Operator::NotExtendsLeft, "[5,6)");
    assert_eq!(ids(&mut driver, &not_left).await?, vec![2, 3]);
    // The pre-existing `&&`, `@>`, `<@` tokens bind against ranges too.
    let overlaps = docs().filter("during", Operator::Overlaps, "[4,6)");
    assert_eq!(ids(&mut driver, &overlaps).await?, vec![1, 2]);
    let contains = docs().filter("during", Operator::Contains, "[2,3)");
    assert_eq!(ids(&mut driver, &contains).await?, vec![1]);
    let contained = docs().filter("during", Operator::ContainedBy, "[0,10)");
    assert_eq!(ids(&mut driver, &contained).await?, vec![1, 2]);
    let subnet = docs().filter("net", Operator::SubnetOrEqual, "10.0.0.0/8");
    assert_eq!(ids(&mut driver, &subnet).await?, vec![1, 3]);
    let supernet =
        Qail::get("gap_docs")
            .columns(["id"])
            .filter("net", Operator::SupernetOrEqual, "10.1.2.3");
    assert_eq!(ids(&mut driver, &supernet).await?, vec![1]);

    let bits = Qail::get("gap_docs")
        .columns_expr(vec![
            Expr::Named("id".into()),
            Expr::Binary {
                left: Box::new(Expr::Named("flags".into())),
                op: BinaryOp::BitAnd,
                right: Box::new(Expr::Literal(Value::Int(4))),
                alias: Some("masked".into()),
            },
            Expr::Binary {
                left: Box::new(Expr::Named("flags".into())),
                op: BinaryOp::ShiftLeft,
                right: Box::new(Expr::Literal(Value::Int(1))),
                alias: Some("shifted".into()),
            },
            Expr::Binary {
                left: Box::new(Expr::Named("flags".into())),
                op: BinaryOp::BitXor,
                right: Box::new(Expr::Literal(Value::Int(1))),
                alias: Some("flipped".into()),
            },
        ])
        .order_asc("id");
    let rows = driver.fetch_all(&bits).await?;
    let got: Vec<(i32, i32, i32)> = rows
        .iter()
        .map(|row| {
            (
                row.get_i32(1).unwrap(),
                row.get_i32(2).unwrap(),
                row.get_i32(3).unwrap(),
            )
        })
        .collect();
    println!("flags & 4, << 1, # 1 -> {got:?}");
    assert_eq!(got, vec![(4, 10, 4), (0, 4, 3), (4, 24, 13)]);
    Ok(())
}

#[tokio::test]
#[ignore = "Requires PostgreSQL at QAIL_TEST_DB_URL"]
async fn live_from_subquery_and_set_returning_function() -> PgResult<()> {
    let mut driver = seeded().await?;

    let inner =
