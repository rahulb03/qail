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
        )
        .await?;

    let before = must_fail(
        driver
            .simple_query("SELECT ARRAY_APPEND(ARRAY[1], 2)[2] FROM qail_sx_one")
            .await,
        "PostgreSQL does not subscript a bare function call",
    );
    println!("before: {before}");
    assert_eq!(before.sqlstate(), Some("42601"));

    let appended = Expr::FunctionCall {
        name: "array_append".to_string(),
        args: vec![
            Expr::ArrayConstructor {
                elements: vec![int(1)],
                alias: None,
            },
            int(2),
        ],
        alias: None,
    };
    let cmd = Qail::get("qail_sx_one").columns_expr([
        cast_text(
            Expr::Subscript {
                expr: Box::new(appended.clone()),
                index: Box::new(int(2)),
                alias: None,
            },
            "second",
        ),
        cast_text(
            Expr::ArraySlice {
                expr: Box::new(appended),
                lower: Some(Box::new(int(1))),
                upper: Some(Box::new(int(2))),
                alias: None,
            },
            "both",
        ),
    ]);
    let rows = fetch(&mut driver, &cmd).await?;
    assert_eq!(text(&rows[0], 0), "2");
    assert_eq!(text(&rows[0], 1), "{1,2}");
    Ok(())
}

#[tokio::test]
#[ignore = "Requires PostgreSQL via QAIL_TEST_DB_URL"]
async fn array_slices_execute() -> PgResult<()> {
    let mut driver = connect().await?;
    driver
        .execute_simple(
            "CREATE TEMP TABLE qail_sx_arrays (arr integer[]);
             INSERT INTO qail_sx_arrays VALUES (ARRAY[10, 20, 30, 40]);",
        )
        .await?;

    let slice = |lower: Option<i64>, upper: Option<i64>, alias: &str| {
        cast_text(
            Expr::ArraySlice {
                expr: Box::new(Expr::Named("arr".to_string())),
                lower: lower.map(|n| Box::new(int(n))),
                upper: upper.map(|n| Box::new(int(n))),
                alias: None,
            },
            alias,
        )
    };
    let cmd = Qail::get("qail_sx_arrays").columns_expr([
        slice(Some(2), Some(3), "mid"),
        slice(None, Some(2), "head"),
        slice(Some(3), None, "tail"),
        slice(None, None, "all_of_it"),
    ]);
    let rows = fetch(&mut driver, &cmd).await?;
    assert_eq!(text(&rows[0], 0), "{20,30}");
    assert_eq!(text(&rows[0], 1), "{10,20}");
    assert_eq!(text(&rows[0], 2), "{30,40}");
    assert_eq!(text(&rows[0], 3), "{10,20,30,40}");

    let dsl = qail_core::parse("get qail_sx_arrays fields arr[2:3]::text as mid, arr[4] as last")
        .expect("DSL slice parses");
    let rows = fetch(&mut driver, &dsl).await?;
    assert_eq!(text(&rows[0], 0), "{20,30}");
    assert_eq!(rows[0].get_i32(1), Some(40));
    Ok(())
}

#[tokio::test]
#[ignore = "Requires PostgreSQL via QAIL_TEST_DB_URL"]
async fn intersect_all_and_except_all_keep_duplicates() -> PgResult<()> {
    let mut driver = connect().await?;
    driver
        .execute_simple(
            "CREATE TEMP TABLE qail_sx_left (id integer);
             CREATE TEMP TABLE qail_sx_right (id integer);
             INSERT INTO qail_sx_left VALUES (1), (1), (1), (2);
             INSERT INTO qail_sx_right VALUES (1), (1), (3);",
        )
        .await?;

    let ids = |rows: &[PgRow]| {
        let mut ids: Vec<i32> = rows.iter().filter_map(|row| row.get_i32(0)).collect();
        ids.sort_unstable();
        ids
    };
