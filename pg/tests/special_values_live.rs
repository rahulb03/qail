//! Live PostgreSQL checks that special values decode the same from the text
//! and binary result formats, under the session settings that change text
//! output (`DateStyle`, `TimeZone`, `bytea_output`).
//!
//! Only SELECT literals and ON COMMIT DROP temp tables; settings are SET LOCAL.
//!
//! Default local target:
//!   QAIL_TEST_DB_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --features chrono --test special_values_live -- --ignored --nocapture

use qail_core::ast::builders::{cast, text};
use qail_core::ast::{Operator, Qail, Value};
use qail_core::transpiler::ToSql;
use qail_pg::protocol::AstEncoder;
use qail_pg::{
    ArrayDimension, Date, FromPg, Numeric, PgArray, PgConnection, PgPool, PgResult, PgRow,
    PoolConfig, Time, Timestamp, TypeError,
};

fn database_url() -> String {
    std::env::var("QAIL_TEST_DB_URL").unwrap_or_else(|_| {
        "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
    })
}

async fn pool() -> PgResult<PgPool> {
    PgPool::connect(
        PoolConfig::from_url(&database_url())?
            .min_connections(0)
            .max_connections(1),
    )
    .await
}

/// The same single-row SELECT fetched in text (0) and binary (1) result format.
async fn text_and_binary(conn: &mut PgConnection, sql: &str) -> PgResult<(PgRow, PgRow)> {
    let mut text = conn.query_rows_with_result_format(sql, &[], 0).await?;
    let mut binary = conn.query_rows_with_result_format(sql, &[], 1).await?;
    assert_eq!(text.len(), 1, "{sql}");
    assert_eq!(binary.len(), 1, "{sql}");
    Ok((text.remove(0), binary.remove(0)))
}

fn raw_text(row: &PgRow, idx: usize) -> String {
    String::from_utf8_lossy(row.get_bytes(idx).unwrap_or_default()).into_owned()
}

/// Text decode must equal binary decode, or fail; it must never differ.
fn assert_text_matches_binary<T: FromPg + PartialEq + std::fmt::Debug>(
    label: &str,
    text: &PgRow,
    binary: &PgRow,
    idx: usize,
) -> Result<T, TypeError> {
    let from_binary = binary
        .try_get::<T>(idx)
        .unwrap_or_else(|err| panic!("{label}: binary decode failed: {err}"));
    let from_text = text.try_get::<T>(idx);
    println!(
        "{label}: text {:?} -> {:?}; binary -> {from_binary:?}",
        raw_text(text, idx),
        from_text
    );
    match from_text {
        Ok(value) => {
            assert_eq!(value, from_binary, "{label}: text and binary disagree");
            Ok(value)
        }
        Err(err) => Err(err),
    }
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL via QAIL_TEST_DB_URL"]
async fn bytea_escape_output_matches_binary() -> PgResult<()> {
    let pool = pool().await?;
    let mut conn = pool.acquire_system().await?;
    let pg = conn.get_mut()?;
    pg.execute_simple("SET LOCAL bytea_output = 'escape'")
        .await?;
    let (text, binary) = text_and_binary(
        pg,
        r"SELECT '\x015c41ff'::bytea, ''::bytea, 'plain'::bytea, '\x5c783030'::bytea",
    )
    .await?;
    for idx in 0..4 {
        assert_text_matches_binary::<Vec<u8>>(&format!("bytea col {idx}"), &text, &binary, idx)
            .unwrap_or_else(|err| panic!("bytea col {idx}: {err}"));
    }
    conn.release_checked().await
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL via QAIL_TEST_DB_URL"]
async fn numeric_and_float_special_values_match_binary() -> PgResult<()> {
    let pool = pool().await?;
    let mut conn = pool.acquire_system().await?;
    let pg = conn.get_mut()?;
    let (text, binary) = text_and_binary(
        pg,
        "SELECT 'Infinity'::numeric, '-Infinity'::numeric, 'NaN'::numeric, 42.50::numeric",
    )
    .await?;
    for idx in 0..4 {
        assert_text_matches_binary::<Numeric>(&format!("numeric col {idx}"), &text, &binary, idx)
            .unwrap_or_else(|err| panic!("numeric col {idx}: {err}"));
    }

    let (text, binary) = text_and_binary(
        pg,
        "SELECT 'Infinity'::float8, '-Infinity'::float8, 'NaN'::float8",
    )
    .await?;
    for idx in 0..3 {
        let t = text.try_get::<f64>(idx).expect("text float");
        let b = binary.try_get::<f64>(idx).expect("binary float");
        println!("float8 col {idx}: text {t} binary {b}");
        assert!(t == b || (t.is_nan() && b.is_nan()));
    }
    conn.release_checked().await
}

#[tokio::test]
#[ignore = "Requires local PostgreSQL via QAIL_TEST_DB_URL"]
async fn time_end_of_day_matches_binary() -> PgResult<()> {
    let pool = pool().await?;
    let mut conn = pool.acquire_system().await?;
    let pg = conn.get_mut()?;
    let (text, binary) =
        text_and_binary(pg, "SELECT '24:00'::time, '23:59:59.999999'::time").await?;
    for idx in 0..2 {
        assert_text_matches_binary::<Time>(&format!("time col {idx}"), &text, &binary, idx)
            .unwrap_or_else(|err| panic!("time col {idx}: {err}"));
    }
    conn.release_checked().await
}

const DATE_EXPRS: &[&str] = &[
    "'2026-09-30'::date",
    "'0044-03-15 BC'::date",
    "'infinity'::date",
    "'-infinity'::date",
];

const TIMESTAMP_EXPRS: &[&str] = &[
    "'2026-09-30 14:05:06.5'::timestamp",
