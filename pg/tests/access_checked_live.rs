//! Live PostgreSQL validation for access-checked qail-pg APIs.
//!
//! Default local target:
//!   podman start qail-pg18-lab
//!   QAIL_ACCESS_DATABASE_URL=postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab \
//!   cargo test -p qail-pg --test access_checked_live -- --ignored --nocapture

use qail_core::access::{
    AccessContext, AccessOperation, AccessPolicy, ColumnRule, TableAccessPolicy,
};
use qail_core::ast::{Qail, Value};
use qail_core::rls::RlsContext;
use qail_pg::{PgDriver, PgError, PgPool, PgResult, PoolConfig};
use uuid::Uuid;

const TENANT_A: &str = "tenant-a";
const TENANT_B: &str = "tenant-b";

fn database_url() -> String {
    std::env::var("QAIL_ACCESS_DATABASE_URL")
        .or_else(|_| std::env::var("QAIL_TEST_DB_URL"))
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| {
            "postgres://qail_lab:qail_lab@127.0.0.1:55432/qail_engine_lab".to_string()
        })
}

fn pool_config_from_url(url: &str) -> PgResult<PoolConfig> {
    let after_scheme = url
        .strip_prefix("postgres://")
        .or_else(|| url.strip_prefix("postgresql://"))
        .ok_or_else(|| PgError::Connection("access live test URL must be postgres://".into()))?;
    let (auth, host_db) = after_scheme
        .rsplit_once('@')
        .ok_or_else(|| PgError::Connection("access live test URL must include user auth".into()))?;
    let (user, password) = auth
        .split_once(':')
        .ok_or_else(|| PgError::Connection("access live test URL must include password".into()))?;
    let (host_port, db_query) = host_db
        .split_once('/')
        .ok_or_else(|| PgError::Connection("access live test URL must include database".into()))?;
    let database = db_query.split('?').next().unwrap_or(db_query);
    let (host, port) = host_port
        .rsplit_once(':')
        .ok_or_else(|| PgError::Connection("access live test URL must include port".into()))?;
    let port = port
        .parse::<u16>()
        .map_err(|err| PgError::Connection(format!("invalid access live test port: {err}")))?;

    Ok(PoolConfig::new_dev(host, port, user, database)
        .password(password)
        .max_connections(2)
        .min_connections(0))
}

fn test_table(prefix: &str) -> String {
    format!("{}_{}", prefix, Uuid::new_v4().simple())
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

async fn connect() -> PgResult<PgDriver> {
    PgDriver::connect_url(&database_url()).await
}

async fn create_access_table(driver: &mut PgDriver, table: &str) -> PgResult<()> {
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {table}"))
        .await?;
    driver
        .execute_simple(&format!(
            "CREATE TABLE {table} (
                id integer PRIMARY KEY,
                name text NOT NULL,
                private_note text,
                tenant_id text
            )"
        ))
        .await
}

async fn drop_table(driver: &mut PgDriver, table: &str) -> PgResult<()> {
    driver
        .execute_simple(&format!("DROP TABLE IF EXISTS {table}"))
        .await
}

async fn drop_role(driver: &mut PgDriver, role: &str) -> PgResult<()> {
    let role = quote_literal(role);
    driver
        .execute_simple(&format!(
            "DO $qail$
             BEGIN
               IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = {role}) THEN
                 EXECUTE format('DROP OWNED BY %I', {role});
                 EXECUTE format('DROP ROLE %I', {role});
               END IF;
             END
             $qail$"
        ))
        .await
}

fn policy_for(table: &str) -> AccessPolicy {
    AccessPolicy::new().with_table(
        table,
        TableAccessPolicy::new()
            .allow_operations([
                AccessOperation::Read,
                AccessOperation::Create,
                AccessOperation::Update,
                AccessOperation::Delete,
            ])
            .read_columns(ColumnRule::only(["id", "name", "tenant_id"]))
            .write_columns(ColumnRule::only(["id", "name", "tenant_id"]))
            .returning_columns(ColumnRule::only(["id", "name", "tenant_id"])),
    )
}

fn access_ctx() -> AccessContext {
    AccessContext::subject("qa-access-live").with_tenant(TENANT_A)
}

fn query_error_string(err: PgError) -> PgResult<String> {
    match err {
        PgError::Query(message) | PgError::Connection(message) | PgError::Encode(message) => {
            Ok(message)
