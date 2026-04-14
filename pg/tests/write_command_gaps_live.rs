//! Live PostgreSQL checks for write-command gaps on TEMP tables: WITH on
//! writes and data-modifying CTEs (E3), ON CONFLICT ON CONSTRAINT (B6),
//! TRUNCATE / LOCK / EXPLAIN natively (A7), Unicode identifiers (D9), and
//! UPDATE subscript / field targets (D15).
//!
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test write_command_gaps_live -- --ignored --nocapture

use qail_core::ast::{Condition, Expr, Operator, Qail, Value};
use qail_pg::{PgDriver, PgResult};

fn database_url() -> String {
    std::env::var("QAIL_TEST_DB_URL").unwrap_or_else(|_| {
        "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
    })
}

/// One text cell from a simple-protocol query (text format).
async fn scalar(driver: &mut PgDriver, sql: &str) -> PgResult<String> {
    let rows = driver.simple_query(sql).await?;
    Ok(rows
        .first()
        .and_then(|row| row.get_string(0))
        .unwrap_or_default())
}

#[tokio::test]
#[ignore = "Requires a live PostgreSQL at QAIL_TEST_DB_URL"]
async fn write_ctes_run_against_the_server() -> PgResult<()> {
    let mut driver = PgDriver::connect_url(&database_url()).await?;
    driver
        .execute_simple(
            "CREATE TEMP TABLE gap_orders (id bigint PRIMARY KEY, status text NOT NULL); \
             CREATE TEMP TABLE gap_items (id bigint PRIMARY KEY, status text NOT NULL); \
             CREATE TEMP TABLE gap_log (id bigint NOT NULL); \
             INSERT INTO gap_items VALUES (1, 'pending'), (2, 'done'), (3, 'pending'); \
             INSERT INTO gap_orders VALUES (10, 'void'), (11, 'open'), (12, 'void')",
        )
        .await?;

    let chosen = || {
        Qail::get("gap_items")
            .columns(["id"])
            .eq("status", "pending")
    };

    // INSERT ... SELECT reading a WITH relation.
    let mut insert = Qail::add("gap_orders")
        .columns(["id", "status"])
        .with("chosen", chosen());
    insert.source_query = Some(Box::new(
        Qail::get("chosen")
            .column("id")
            .select_expr(Expr::Literal(Value::String("copied".into()))),
    ));
    let inserted = driver.execute(&insert).await?;
    println!("E3 INSERT ... SELECT via WITH: {inserted} rows");
    assert_eq!(inserted, 2);

    // UPDATE ... FROM a WITH relation: WITH binds $1, SET binds $2.
    let update = Qail::set("gap_orders")
        .set_value("status", "picked")
        .update_from(["chosen"])
        .filter_cond(Condition {
            left: Expr::Named("gap_orders.id".into()),
            op: Operator::Eq,
            value: Value::Column("chosen.id".into()),
            is_array_unnest: false,
        })
        .with("chosen", chosen());
    let updated = driver.execute(&update).await?;
    let picked = scalar(
        &mut driver,
        "SELECT string_agg(id::text, ',' ORDER BY id) FROM gap_orders WHERE status = 'picked'",
    )
    .await?;
    println!("E3 UPDATE ... FROM via WITH: {updated} rows; picked ids = {picked}");
    assert_eq!(picked, "1,3");

    // Data-modifying CTE read by the top-level SELECT.
    let deleted = Qail::get("gone").with(
        "gone",
        Qail::del("gap_orders")
            .eq("status", "void")
            .returning(["id"]),
    );
    let rows = driver.fetch_all(&deleted).await?;
    let mut ids: Vec<i64> = rows.iter().filter_map(|row| row.get_i64(0)).collect();
    ids.sort_unstable();
    let left = scalar(
        &mut driver,
        "SELECT count(*) FROM gap_orders WHERE status = 'void'",
    )
    .await?;
    println!(
        "E3 WITH gone AS (DELETE ... RETURNING id) SELECT: returned {ids:?}; void rows left = {left}"
    );
    assert_eq!(ids, [10, 12]);
    assert_eq!(left, "0");

    // Data-modifying CTE feeding a top-level INSERT.
    let mut moved = Qail::add("gap_log").columns(["id"]).with(
        "moved",
        Qail::set("gap_orders")
            .set_value("status", "archived")
            .eq("status", "open")
            .returning(["id"]),
    );
    moved.source_query = Some(Box::new(Qail::get("moved").columns(["id"])));
    let logged = driver.execute(&moved).await?;
    let log = scalar(&mut driver, "SELECT string_agg(id::text, ',') FROM gap_log").await?;
    println!(
        "E3 WITH moved AS (UPDATE ... RETURNING id) INSERT ... SELECT: {logged} rows; log = {log}"
    );
    assert_eq!(log, "11");

    // The server enforces the same nesting rule the encoder applies.
    let server = driver
        .simple_query(
            "SELECT * FROM gap_items WHERE id IN \
             (WITH d AS (DELETE FROM gap_log RETURNING id) SELECT id FROM d)",
        )
        .await
        .map(|rows| rows.len());
    println!("server, write CTE in a subquery: {server:?}");
    assert!(server.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "Requires a live PostgreSQL at QAIL_TEST_DB_URL"]
async fn conflict_constraint_and_action_parity_run_against_the_server() -> PgResult<()> {
    let mut driver = PgDriver::connect_url(&database_url()).await?;
    driver
        .execute_simple(
            "CREATE TEMP TABLE gap_slots (id bigint, code text, status text, \
             CONSTRAINT gap_slots_code_key UNIQUE (code)); \
             INSERT INTO gap_slots VALUES (1, 'A', 'open')",
        )
        .await?;
