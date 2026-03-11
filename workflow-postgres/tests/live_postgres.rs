use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use qail_core::ast::Qail;
use qail_pg::{PgDriver, PgPool, PoolConfig};
use qail_workflow::{
    ChannelKind, ChargeRequest, ChargeResponse, PaymentKind, WorkflowContext, WorkflowCursor,
    WorkflowCursorFrame, WorkflowDefinition, WorkflowError, WorkflowExecutor, WorkflowLease,
    WorkflowOperation, WorkflowOperationKind, WorkflowOperationStatus, WorkflowPendingWait,
    WorkflowRunOptions, WorkflowSideEffect, WorkflowSideEffectKind, WorkflowSideEffectStatus,
    WorkflowStep, timeout_due_workflows,
};
use qail_workflow_postgres::{PgWorkflowExecutor, PgWorkflowStore, PgWorkflowTables};

struct NoopExecutor;

fn assert_error_contains<T: std::fmt::Debug>(result: Result<T, WorkflowError>, expected: &str) {
    let err = result.expect_err("operation should fail");
    assert!(
        err.to_string().contains(expected),
        "expected error to contain {expected:?}, got {err}"
    );
}

fn live_timestamp(ts: chrono::DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Micros, true)
}

async fn set_operation_updated_at(
    database_url: &str,
    tables: &PgWorkflowTables,
    workflow_id: &str,
    idempotency_key: &str,
    updated_at: &str,
) {
    let mut driver = PgDriver::connect_url(database_url).await.unwrap();
    let cmd = Qail::set(&tables.operations)
        .set_value("updated_at", updated_at.to_string())
        .eq("workflow_id", workflow_id)
        .eq("idempotency_key", idempotency_key);
    assert_eq!(driver.execute(&cmd).await.unwrap(), 1);
}

async fn set_side_effect_updated_at(
    database_url: &str,
    tables: &PgWorkflowTables,
    operation_id: &str,
    updated_at: &str,
) {
    let mut driver = PgDriver::connect_url(database_url).await.unwrap();
    let cmd = Qail::set(&tables.side_effects)
        .set_value("updated_at", updated_at.to_string())
        .eq("operation_id", operation_id);
    assert_eq!(driver.execute(&cmd).await.unwrap(), 1);
}

#[async_trait]
impl WorkflowExecutor for NoopExecutor {
    async fn execute_query(&self, _cmd_json: &str) -> Result<serde_json::Value, WorkflowError> {
        Err(WorkflowError::Other(
            "live storage test does not execute app queries".to_string(),
        ))
    }

    async fn send_notification(
        &self,
        _channel: &ChannelKind,
        _recipient: &str,
        _template: &str,
        _params: &serde_json::Value,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }

    async fn save_state(&self, _ctx: &WorkflowContext) -> Result<(), WorkflowError> {
        unreachable!("PgWorkflowExecutor must override storage hooks")
    }

    async fn load_state(
        &self,
        _workflow_id: &str,
    ) -> Result<Option<WorkflowContext>, WorkflowError> {
        unreachable!("PgWorkflowExecutor must override storage hooks")
    }

    async fn create_charge(
        &self,
        _provider: &PaymentKind,
        _request: ChargeRequest,
    ) -> Result<ChargeResponse, WorkflowError> {
        Err(WorkflowError::Other(
            "live storage test does not execute charges".to_string(),
        ))
    }
}

#[tokio::test]
async fn live_postgres_storage_runtime_guarantees() {
    let Ok(database_url) = std::env::var("QAIL_WORKFLOW_PG_DATABASE_URL") else {
        eprintln!("skipping live test; QAIL_WORKFLOW_PG_DATABASE_URL is not set");
        return;
    };

    let suffix = Utc::now()
        .timestamp_nanos_opt()
        .expect("timestamp should fit");
    let tables = PgWorkflowTables {
        states: format!("qail_workflow_states_{suffix}"),
        leases: format!("qail_workflow_leases_{suffix}"),
        operations: format!("qail_workflow_operations_{suffix}"),
        side_effects: format!("qail_workflow_side_effects_{suffix}"),
    };
    let store = PgWorkflowStore::connect_url(&database_url)
        .await
        .unwrap()
