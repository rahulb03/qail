//! PostgreSQL MERGE integration tests for qail-pg.
//!
//! These are ignored by default because they require a live PostgreSQL server.
//! For local runs:
//! `QAIL_MERGE_DATABASE_URL=postgres://qail:qail@127.0.0.1:55432/qail_test \
//! cargo test -p qail-pg --test merge_integration -- --ignored --nocapture`

use qail_core::ast::{Expr, Operator, Qail};
use qail_core::parser::parse;
use qail_core::rls::RlsContext;
use qail_pg::{PgDriver, PgError, PgResult};
use uuid::Uuid;

const TENANT_A: &str = "tenant-a";
const TENANT_B: &str = "tenant-b";

fn database_url() -> String {
    std::env::var("QAIL_MERGE_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| "postgres://qail:qail@127.0.0.1:55432/qail_test".to_string())
}

fn test_table(prefix: &str) -> String {
    format!("{}_{}", prefix, Uuid::new_v4().simple())
}

async fn connect() -> PgResult<PgDriver> {
    PgDriver::connect_url(&database_url()).await
}

async fn create_merge_tables(driver: &mut PgDriver, target: &str, source: &str) -> PgResult<()> {
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {target}"))
        .await?;
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {source}"))
        .await?;
    driver
        .execute_simple(&format!(
            "CREATE TABLE {target} (
                id integer PRIMARY KEY,
                name text NOT NULL,
                status text NOT NULL,
                tenant_id text
            )"
        ))
        .await?;
    driver
        .execute_simple(&format!(
            "CREATE TABLE {source} (
                id integer PRIMARY KEY,
                name text NOT NULL,
                status text NOT NULL,
                tenant_id text
            )"
        ))
        .await?;
    Ok(())
}

async fn drop_merge_tables(driver: &mut PgDriver, target: &str, source: &str) -> PgResult<()> {
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {target}"))
        .await?;
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {source}"))
        .await?;
    Ok(())
}

async fn create_expression_merge_tables(
    driver: &mut PgDriver,
    target: &str,
    source: &str,
) -> PgResult<()> {
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {target}"))
        .await?;
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {source}"))
        .await?;
    driver
        .execute_simple(&format!(
            "CREATE TABLE {target} (
                id integer PRIMARY KEY,
                name text NOT NULL,
                score integer NOT NULL,
                tier text NOT NULL,
                status text NOT NULL,
                profile jsonb NOT NULL,
                tenant_id text
            )"
        ))
        .await?;
    driver
        .execute_simple(&format!(
            "CREATE TABLE {source} (
                external_id text PRIMARY KEY,
                name text,
                score integer NOT NULL,
                profile jsonb NOT NULL,
                deleted_at timestamptz,
                tenant_id text
            )"
        ))
        .await?;
    Ok(())
}

async fn rows_for(
    driver: &mut PgDriver,
    table: &str,
) -> PgResult<Vec<(i32, String, String, String)>> {
    let rows = driver
        .fetch_all(
            &Qail::get(table)
                .columns(["id", "name", "status", "tenant_id"])
