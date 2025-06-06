//! Live PostgreSQL checks that one predicate means the same thing in WHERE,
//! CASE, JOIN and projections, that bound subqueries outside the projection
//! share the statement's parameters, and that the null-safe / boolean
//! predicates return PostgreSQL's results, not `=` / `<>` results.
//!
//! Uses TEMP tables only.
//!
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test predicate_contexts_live -- --ignored --nocapture

use qail_core::ast::builders::{between, case_when, col, is_in};
use qail_core::ast::{BinaryOp, Condition, Expr, Operator, Qail, SortOrder, Value};
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgDriver, PgResult};

fn database_url() -> String {
    std::env::var("QAIL_TEST_DB_URL").unwrap_or_else(|_| {
        "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
    })
}

fn condition(left: &str, op: Operator, value: Value) -> Condition {
    Condition {
        left: col(left),
        op,
        value,
        is_array_unnest: false,
    }
}

fn items_with_status(status: &str) -> Expr {
    Expr::Subquery {
        query: Box::new(
            Qail::get("qp_items")
                .columns(["id"])
                .filter("status", Operator::Eq, status)
                .order_by("id", SortOrder::Asc)
                .limit(1),
        ),
        alias: None,
    }
}

/// Run `cmd`, print its SQL and rows, return rows as text (`NULL` for NULL).
async fn rows(driver: &mut PgDriver, label: &str, cmd: &Qail) -> PgResult<Vec<Vec<String>>> {
    let (sql, params) = AstEncoder::encode_cmd_sql(cmd).expect("encode");
    let rows = driver.fetch_all_uncached(cmd).await?;
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            (0..row.len())
                .map(|i| row.get_string(i).unwrap_or_else(|| "NULL".to_string()))
                .collect()
        })
        .collect();
    println!("{label}: {sql} [binds={}] -> {rows:?}", params.len());
    Ok(rows)
}

fn ids(rows: &[Vec<String>]) -> Vec<&str> {
    rows.iter().map(|row| row[0].as_str()).collect()
}

async fn setup(driver: &mut PgDriver) -> PgResult<()> {
    driver
        .execute_simple(
            "CREATE TEMP TABLE qp_items (id int PRIMARY KEY, status text);
             CREATE TEMP TABLE qp_orders (
                 id int PRIMARY KEY, item_id int, status text, prev_status text,
                 flag boolean, amount int, coupon text, payload jsonb);
             INSERT INTO qp_items VALUES (1, 'pending'), (2, 'done'), (3, 'pending');
             INSERT INTO qp_orders VALUES
                 (1, 1, 'paid', 'paid', true, 2, NULL, '{\"a\": 1}'),
                 (2, 2, 'open', 'paid', false, 5, 'X', '{\"b\": 1}'),
                 (3, NULL, NULL, NULL, NULL, 9, NULL, NULL);",
        )
        .await
}

#[tokio::test]
#[ignore = "Requires a local PostgreSQL; set QAIL_TEST_DB_URL"]
async fn predicates_agree_across_where_case_join_and_projection() -> PgResult<()> {
    let mut driver = PgDriver::connect_url(&database_url()).await?;
    setup(&mut driver).await?;

    // D1: the same BETWEEN in WHERE, CASE and JOIN.
    let where_rows = rows(
        &mut driver,
        "where between",
        &Qail::get("qp_orders")
            .columns(["id"])
            .filter_cond(between("amount", 1, 3))
            .order_by("id", SortOrder::Asc),
    )
    .await?;
    assert_eq!(ids(&where_rows), ["1"]);

    let case_rows = rows(
        &mut driver,
        "case between",
        &Qail::get("qp_orders")
            .columns(["id"])
            .columns_expr([
                case_when(between("amount", 1, 3), Expr::Literal(Value::Int(1)))
                    .otherwise(Expr::Literal(Value::Int(0)))
                    .alias("in_range"),
            ])
            .order_by("id", SortOrder::Asc),
    )
    .await?;
    assert_eq!(case_rows, [["1", "1"], ["2", "0"], ["3", "0"]]);

    let join_rows = rows(
        &mut driver,
        "join between/in/is null",
        &Qail::get("qp_items i")
            .columns(["i.id", "o.id"])
            .left_join_conds(
                "qp_orders o",
                vec![
                    Condition {
                        left: col("o.item_id"),
