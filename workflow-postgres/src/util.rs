use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use qail_core::ast::{Expr, Value as QailValue};
use qail_pg::{PgDriver, PgError, PgRow, PooledConnection};
use qail_workflow::{WorkflowError, WorkflowOperationKind};

pub(crate) const STATUS_STARTED: &str = "started";
pub(crate) const STATUS_COMPLETED: &str = "completed";
pub(crate) const STATUS_FAILED: &str = "failed";

const DUPLICATE_SQLSTATE: &str = "23505";

pub(crate) fn excluded(column: &str) -> Expr {
    Expr::Named(format!("EXCLUDED.{column}"))
}

pub(crate) fn option_string(value: Option<String>) -> QailValue {
    value.map(QailValue::String).unwrap_or(QailValue::Null)
}

pub(crate) fn timestamp(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub(crate) fn deadline_from_duration(ttl: Duration) -> Result<DateTime<Utc>, WorkflowError> {
    deadline_after(Utc::now(), ttl)
}

pub(crate) fn deadline_after(
    start: DateTime<Utc>,
    ttl: Duration,
) -> Result<DateTime<Utc>, WorkflowError> {
    let ttl = chrono::Duration::from_std(ttl)
        .map_err(|_| WorkflowError::Other("Workflow Postgres duration is too large".to_string()))?;
    start
        .checked_add_signed(ttl)
        .ok_or_else(|| WorkflowError::Other("Workflow Postgres deadline overflowed".to_string()))
}

pub(crate) fn is_stale_timestamp(
    value: &str,
    now: DateTime<Utc>,
    ttl: Duration,
    name: &str,
) -> Result<bool, WorkflowError> {
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|err| {
            WorkflowError::Other(format!(
                "Workflow Postgres timestamp '{name}' is invalid: {err}"
            ))
        })?
        .with_timezone(&Utc);
    let stale_at = deadline_after(parsed, ttl)?;
    Ok(stale_at <= now)
}

pub(crate) fn operation_kind_text(kind: &WorkflowOperationKind) -> String {
    match kind {
        WorkflowOperationKind::Run => {
            serde_json::json!(["qail-workflow-operation", 1, "run"]).to_string()
        }
        WorkflowOperationKind::Resume { event } => {
            serde_json::json!(["qail-workflow-operation", 1, "resume", event]).to_string()
        }
        WorkflowOperationKind::Timeout => {
            serde_json::json!(["qail-workflow-operation", 1, "timeout"]).to_string()
        }
    }
}

pub(crate) fn required_string(
    row: &PgRow,
    idx: usize,
    name: &str,
) -> Result<String, WorkflowError> {
    row.get_string(idx)
        .ok_or_else(|| WorkflowError::Other(format!("Workflow Postgres row missing '{name}'")))
}

pub(crate) fn optional_json(
    row: &PgRow,
    idx: usize,
) -> Result<Option<serde_json::Value>, WorkflowError> {
    row.get_string(idx)
        .map(|value| serde_json::from_str(&value).map_err(json_error))
        .transpose()
}

pub(crate) fn json_error(err: serde_json::Error) -> WorkflowError {
    WorkflowError::Other(format!("Workflow Postgres JSON error: {err}"))
}

pub(crate) fn pg_error(err: PgError) -> WorkflowError {
    WorkflowError::Other(format!("Workflow Postgres error: {err}"))
}

pub(crate) fn missing_started_row(kind: &str, id: &str) -> WorkflowError {
    WorkflowError::Other(format!(
        "Workflow {kind} '{id}' was not found in started state"
    ))
}

pub(crate) fn is_duplicate(err: &PgError) -> bool {
    err.sqlstate() == Some(DUPLICATE_SQLSTATE)
}

pub(crate) async fn finish_tx<T>(
    driver: &mut PgDriver,
    result: Result<T, WorkflowError>,
) -> Result<T, WorkflowError> {
    match result {
        Ok(value) => {
            driver.commit().await.map_err(pg_error)?;
            Ok(value)
        }
        Err(err) => {
            let _ = driver.rollback().await;
            Err(err)
        }
    }
}
