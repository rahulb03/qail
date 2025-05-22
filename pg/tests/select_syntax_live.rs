//! Live PostgreSQL checks for SELECT syntax emission: qualified wildcards,
//! subscript grouping, set-operation ALL forms, CTE materialization and
//! SEARCH/CYCLE, window frame modes, array slices, DSL expression parity,
//! and row-lock options. Every query goes through the native encoder.
//!
//! All tests except `row_lock_options_across_sessions` use TEMP tables.
//! That one needs a database where it may create and drop a scratch table,
//! because a lock held by one session is only visible to another on a real
//! table.
//!
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test select_syntax_live -- --ignored --nocapture

use qail_core::ast::{
    Condition, CteCycle, CteSearch, CteSearchOrder, Expr, FrameBound, FrameExclusion, Operator,
    Qail, SetOp, SortOrder, Value, WindowFrame, values::IntervalUnit,
};
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgDriver, PgResult, PgRow};
use uuid::Uuid;

fn database_url() -> String {
    std::env::var("QAIL_TEST_DB_URL").unwrap_or_else(|_| {
        "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
    })
}

async fn connect() -> PgResult<PgDriver> {
    PgDriver::connect_url(&database_url()).await
}

async fn fetch(driver: &mut PgDriver, cmd: &Qail) -> PgResult<Vec<PgRow>> {
    let (sql, _) = AstEncoder::encode_cmd_sql(cmd).expect("native encode");
    println!("SQL: {sql}");
    driver.fetch_all_uncached(cmd).await
}

fn must_fail(result: PgResult<Vec<PgRow>>, why: &str) -> qail_pg::PgError {
    match result {
        Ok(rows) => panic!("{why}: got {} rows", rows.len()),
        Err(err) => err,
    }
}

fn text(row: &PgRow, idx: usize) -> String {
    row.get_string(idx).unwrap_or_else(|| "<null>".to_string())
}

fn cast_text(expr: Expr, alias: &str) -> Expr {
    Expr::Cast {
        expr: Box::new(expr),
        target_type: "text".to_string(),
        alias: Some(alias.to_string()),
    }
}

fn int(n: i64) -> Expr {
    Expr::Literal(Value::Int(n))
}

#[tokio::test]
#[ignore = "Requires PostgreSQL via QAIL_TEST_DB_URL"]
async fn qualified_wildcard_returns_the_relation_columns() -> PgResult<()> {
    let mut driver = connect().await?;
    driver
        .execute_simple(
            "CREATE TEMP TABLE qail_sx_people (id integer, name text);
             INSERT INTO qail_sx_people VALUES (1, 'ada');",
        )
        .await?;

    // The text the encoder used to send: a column literally named `*`.
    let before = must_fail(
        driver
            .simple_query("SELECT qail_sx_people.\"*\" FROM qail_sx_people")
            .await,
        "quoted star names a column that does not exist",
    );
    println!("before: {before}");
    assert_eq!(before.sqlstate(), Some("42703"));

    let rows = fetch(
        &mut driver,
        &Qail::get("qail_sx_people").columns(["qail_sx_people.*"]),
    )
    .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].len(), 2);
    assert_eq!(rows[0].get_i32(0), Some(1));
    assert_eq!(text(&rows[0], 1), "ada");

    let rows = fetch(
        &mut driver,
        &Qail::get("qail_sx_people p").columns(["p.*", "p.id"]),
    )
    .await?;
    assert_eq!(rows[0].len(), 3);
    assert_eq!(rows[0].get_i32(2), Some(1));
    Ok(())
}

#[tokio::test]
#[ignore = "Requires PostgreSQL via QAIL_TEST_DB_URL"]
async fn function_result_subscript_executes() -> PgResult<()> {
    let mut driver = connect().await?;
    driver
        .execute_simple(
            "CREATE TEMP TABLE qail_sx_one (id integer); INSERT INTO qail_sx_one VALUES (1);",
