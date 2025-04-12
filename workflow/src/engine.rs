//! Workflow engine — the executor trait and step runner.
//!
//! Consumers implement `WorkflowExecutor` to connect the engine
//! to their database driver and notification channels.

use async_trait::async_trait;
use std::cmp::Ordering;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

use crate::channel::ChannelKind;
use crate::context::{
    WorkflowBranchCursorSelection, WorkflowContext, WorkflowCursor, WorkflowCursorFrame,
    WorkflowPendingWait,
};
use crate::payment::{ChargeRequest, ChargeResponse, Currency, OrderOrigin, PaymentKind};
use crate::registry::{StateTransition, WorkflowDefinition};
use crate::runtime::{
    WorkflowLease, WorkflowOperation, WorkflowOperationKind, WorkflowOperationStatus,
    WorkflowRunOptions, WorkflowSideEffect, WorkflowSideEffectKind, WorkflowSideEffectStatus,
    WorkflowTimeoutOutcome,
};
use crate::step::{WorkflowBranchCondition, WorkflowStep};

const WORKFLOW_QUERY_WIRE_MAGIC: &str = "QAIL-CMD/1\n";
const WORKFLOW_QUERY_AST_WIRE_MAGIC: &str = "QAIL-CMD/2\n";

/// A single legacy query payload detected in a workflow definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyQueryPayloadIssue {
    /// Transition source state containing the step.
    pub transition_from: String,
    /// Transition destination state containing the step.
    pub transition_to: String,
    /// Path to the offending step inside the transition.
    pub step_path: String,
    /// Short preview of the legacy payload (escaped, truncated).
    pub payload_preview: String,
}

/// Return legacy query payload issues found in a workflow definition.
///
/// A query payload is considered legacy when `cmd_json` does not start with
/// a supported QAIL wire text magic (`QAIL-CMD/1\n` or `QAIL-CMD/2\n`).
///
/// This helper is intended for cutover audits before loading persisted workflows
/// into runtime execution.
pub fn collect_legacy_query_payload_issues(
    definition: &WorkflowDefinition,
) -> Vec<LegacyQueryPayloadIssue> {
    let mut out = Vec::new();
    for transition in &definition.transitions {
        collect_legacy_query_payload_issues_in_steps(
            &transition.from,
            &transition.to,
            &transition.steps,
            "",
            &mut out,
        );
    }
    out
}

fn collect_legacy_query_payload_issues_in_steps(
    transition_from: &str,
    transition_to: &str,
    steps: &[WorkflowStep],
    path_prefix: &str,
    out: &mut Vec<LegacyQueryPayloadIssue>,
) {
    for (idx, step) in steps.iter().enumerate() {
        let step_path = if path_prefix.is_empty() {
            format!("steps[{idx}]")
        } else {
            format!("{path_prefix}.steps[{idx}]")
        };

        match step {
            WorkflowStep::Query { cmd_json, .. } => {
                if !is_current_workflow_query_wire(cmd_json) {
                    out.push(LegacyQueryPayloadIssue {
                        transition_from: transition_from.to_string(),
                        transition_to: transition_to.to_string(),
                        step_path,
                        payload_preview: summarize_payload_preview(cmd_json),
                    });
                }
            }
            WorkflowStep::Wait { on_timeout, .. } => {
                collect_legacy_query_payload_issues_in_steps(
                    transition_from,
                    transition_to,
                    on_timeout,
                    &format!("{step_path}.on_timeout"),
                    out,
                );
            }
            WorkflowStep::Branch {
                branches, default, ..
            } => {
                for (branch_idx, (branch_value, branch_steps)) in branches.iter().enumerate() {
                    collect_legacy_query_payload_issues_in_steps(
                        transition_from,
                        transition_to,
                        branch_steps,
                        &format!("{step_path}.branches[{branch_idx}:{branch_value}]"),
                        out,
                    );
                }
                collect_legacy_query_payload_issues_in_steps(
                    transition_from,
                    transition_to,
                    default,
                    &format!("{step_path}.default"),
                    out,
                );
            }
            WorkflowStep::BranchWhen {
                branches, default, ..
            } => {
                for (branch_idx, (condition, branch_steps)) in branches.iter().enumerate() {
                    collect_legacy_query_payload_issues_in_steps(
                        transition_from,
                        transition_to,
                        branch_steps,
                        &format!("{step_path}.branch_when[{branch_idx}:{condition:?}]"),
                        out,
                    );
                }
                collect_legacy_query_payload_issues_in_steps(
                    transition_from,
                    transition_to,
                    default,
                    &format!("{step_path}.default"),
                    out,
                );
            }
            WorkflowStep::ForEach { steps: nested, .. } => {
                collect_legacy_query_payload_issues_in_steps(
                    transition_from,
                    transition_to,
                    nested,
                    &format!("{step_path}.for_each"),
                    out,
                );
            }
            WorkflowStep::Notify { .. }
            | WorkflowStep::Transition { .. }
            | WorkflowStep::Log { .. }
            | WorkflowStep::Charge { .. } => {}
        }
    }
}

fn summarize_payload_preview(cmd_json: &str) -> String {
    const MAX_CHARS: usize = 64;
    let escaped = cmd_json.replace('\n', "\\n");
    let mut preview = escaped.chars().take(MAX_CHARS).collect::<String>();
    if escaped.chars().count() > MAX_CHARS {
        preview.push_str("...");
    }
    preview
}

fn is_current_workflow_query_wire(cmd_json: &str) -> bool {
    cmd_json.starts_with(WORKFLOW_QUERY_WIRE_MAGIC)
        || cmd_json.starts_with(WORKFLOW_QUERY_AST_WIRE_MAGIC)
}

/// Errors that can occur during workflow execution.
#[derive(Debug)]
pub enum WorkflowError {
    /// Query execution failed
    QueryFailed(String),
    /// Notification delivery failed
    NotifyFailed(String),
    /// No transition found for current state
    NoTransition {
        /// Current state that has no outgoing transition.
        state: String,
        /// Workflow definition name.
        workflow: String,
    },
    /// Context key not found
    MissingContextKey(String),
    /// Workflow has reached a terminal state
    AlreadyTerminal(String),
    /// State persistence failed
    PersistenceFailed(String),
    /// Timeout reached while waiting
    Timeout {
        /// Name of the event that timed out.
        event: String,
    },
    /// Payment charge creation failed
    ChargeFailed(String),
    /// Generic error
    Other(String),
}

impl std::fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkflowError::QueryFailed(e) => write!(f, "Query failed: {}", e),
            WorkflowError::NotifyFailed(e) => write!(f, "Notification failed: {}", e),
            WorkflowError::NoTransition { state, workflow } => {
                write!(
                    f,
                    "No transition from '{}' in workflow '{}'",
                    state, workflow
                )
            }
            WorkflowError::MissingContextKey(k) => write!(f, "Context key not found: {}", k),
            WorkflowError::AlreadyTerminal(s) => write!(f, "Workflow already terminal: {}", s),
            WorkflowError::PersistenceFailed(e) => write!(f, "Persistence failed: {}", e),
            WorkflowError::Timeout { event } => write!(f, "Timeout waiting for: {}", event),
            WorkflowError::ChargeFailed(e) => write!(f, "Charge failed: {}", e),
            WorkflowError::Other(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for WorkflowError {}

/// Executor trait — consumers implement this to connect workflows to their infrastructure.
///
/// This is the bridge between `qail-workflow` (domain-agnostic) and your app
/// (domain-specific). Your app provides the database driver, notification channels,
/// and state persistence.
///
/// # Example
///
/// ```rust,ignore
/// struct MyExecutor { pg: PgDriver, waba: WabaClient }
///
/// #[async_trait]
/// impl WorkflowExecutor for MyExecutor {
///     async fn execute_query(&self, cmd_json: &str) -> Result<Value, WorkflowError> {
///         let cmd: Qail = qail_core::wire::decode_cmd_text(cmd_json)
///             .map_err(WorkflowError::QueryFailed)?;
///         let rows = self.pg.fetch_all(&cmd).await?;
///         Ok(rows_to_json(rows))
///     }
///
///     async fn send_notification(
///         &self, channel: &ChannelKind, recipient: &str,
///         template: &str, params: &Value,
///     ) -> Result<(), WorkflowError> {
///         self.waba.send_template(recipient, template, params).await
///     }
///
///     async fn save_state(&self, ctx: &WorkflowContext) -> Result<(), WorkflowError> {
///         // Persist to _qail_workflow_states table
///     }
///
///     async fn load_state(&self, workflow_id: &str) -> Result<Option<WorkflowContext>, WorkflowError> {
///         // Load from _qail_workflow_states table
///     }
/// }
/// ```
// See NotifyChannel: async_trait's #[must_use] and clippy 1.99.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait WorkflowExecutor: Send + Sync {
    /// Execute a QAIL query (QAIL wire text) and return results.
    async fn execute_query(&self, cmd_json: &str) -> Result<Value, WorkflowError>;

    /// Send a notification through a channel.
    async fn send_notification(
        &self,
        channel: &ChannelKind,
        recipient: &str,
        template: &str,
        params: &Value,
    ) -> Result<(), WorkflowError>;

    /// Persist the workflow state (for crash recovery).
    async fn save_state(&self, ctx: &WorkflowContext) -> Result<(), WorkflowError>;

    /// Load a previously persisted workflow state.
    async fn load_state(&self, workflow_id: &str)
    -> Result<Option<WorkflowContext>, WorkflowError>;

    /// Create a payment charge via the appropriate provider.
    ///
    /// The engine resolves the charge parameters from context and
    /// delegates to the provider matching `provider_kind`.
    /// Implementations should look up the registered `PaymentProvider`
    /// and call `create_charge()` on it.
    async fn create_charge(
        &self,
        provider: &PaymentKind,
        request: ChargeRequest,
    ) -> Result<ChargeResponse, WorkflowError>;

    /// Acquire a per-workflow lease before executing a workflow operation.
    ///
    /// The default implementation allows execution. Production executors should
    /// back this with a DB/advisory lock or lease row keyed by `workflow_id`.
    async fn acquire_workflow_lease(&self, _lease: &WorkflowLease) -> Result<bool, WorkflowError> {
        Ok(true)
    }

    /// Release a per-workflow lease after a workflow operation finishes.
    async fn release_workflow_lease(&self, _lease: &WorkflowLease) -> Result<(), WorkflowError> {
        Ok(())
    }

    /// Begin or replay-detect an idempotent workflow operation.
    ///
    /// Production executors should key this by `(workflow_id, idempotency_key)`.
    async fn begin_workflow_operation(
        &self,
        _operation: &WorkflowOperation,
    ) -> Result<WorkflowOperationStatus, WorkflowError> {
        Ok(WorkflowOperationStatus::Started)
    }

    /// Mark an idempotent workflow operation as completed.
    async fn complete_workflow_operation(
        &self,
        _operation: &WorkflowOperation,
        _state: &str,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }

    /// Mark an idempotent workflow operation as failed.
    async fn fail_workflow_operation(
        &self,
        _operation: &WorkflowOperation,
        _error: &str,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }

    /// Return workflow ids whose wait deadlines are due for timeout handling.
    ///
    /// The workflow crate does not spawn a background worker. Apps can expose
    /// their own scheduler by implementing this hook and calling
    /// [`timeout_due_workflows`].
    async fn load_due_workflow_timeouts(
        &self,
        _workflow_name: &str,
        _now: DateTime<Utc>,
        _limit: usize,
    ) -> Result<Vec<String>, WorkflowError> {
        Ok(Vec::new())
    }

    /// Begin or replay-detect an idempotent side-effect operation.
    async fn begin_workflow_side_effect(
        &self,
        _operation: &WorkflowSideEffect,
    ) -> Result<WorkflowSideEffectStatus, WorkflowError> {
        Ok(WorkflowSideEffectStatus::Execute)
    }

    /// Mark a side effect as completed, optionally storing its result.
    async fn complete_workflow_side_effect(
        &self,
        _operation: &WorkflowSideEffect,
        _result: Option<&Value>,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }

    /// Mark a side effect as failed so a later retry can make a fresh attempt.
    ///
    /// Backends that retry failed side effects should only use this for errors
    /// returned by the app/provider before the workflow engine records a
    /// completed side-effect result. External providers should still receive
    /// stable idempotency keys where duplicate delivery/charge risk matters.
    async fn fail_workflow_side_effect(
        &self,
        _operation: &WorkflowSideEffect,
        _error: &str,
    ) -> Result<(), WorkflowError> {
        Ok(())
    }

    /// Execute a QAIL query with a stable workflow side-effect id.
    async fn execute_query_once(
        &self,
        operation: &WorkflowSideEffect,
        cmd_json: &str,
    ) -> Result<Value, WorkflowError> {
        match self.begin_workflow_side_effect(operation).await? {
            WorkflowSideEffectStatus::Execute => {
                let result = match self.execute_query(cmd_json).await {
                    Ok(result) => result,
                    Err(err) => {
                        let _ = self
                            .fail_workflow_side_effect(operation, &err.to_string())
                            .await;
                        return Err(err);
                    }
                };
                self.complete_workflow_side_effect(operation, Some(&result))
                    .await?;
                Ok(result)
            }
            WorkflowSideEffectStatus::AlreadyCompleted { result } => result.ok_or_else(|| {
                WorkflowError::Other(format!(
                    "Workflow side effect '{}' completed without a stored query result",
                    operation.operation_id
                ))
            }),
        }
    }

    /// Send a notification with a stable workflow side-effect id.
    async fn send_notification_once(
        &self,
        operation: &WorkflowSideEffect,
        channel: &ChannelKind,
        recipient: &str,
        template: &str,
        params: &Value,
    ) -> Result<(), WorkflowError> {
        match self.begin_workflow_side_effect(operation).await? {
            WorkflowSideEffectStatus::Execute => {
                if let Err(err) = self
                    .send_notification(channel, recipient, template, params)
                    .await
                {
                    let _ = self
                        .fail_workflow_side_effect(operation, &err.to_string())
                        .await;
                    return Err(err);
                }
                self.complete_workflow_side_effect(operation, None).await
            }
            WorkflowSideEffectStatus::AlreadyCompleted { .. } => Ok(()),
        }
    }

    /// Create a payment charge with a stable workflow side-effect id.
    async fn create_charge_once(
        &self,
        operation: &WorkflowSideEffect,
        provider: &PaymentKind,
        mut request: ChargeRequest,
    ) -> Result<ChargeResponse, WorkflowError> {
        match self.begin_workflow_side_effect(operation).await? {
            WorkflowSideEffectStatus::Execute => {
                if request.idempotency_key.is_none() {
                    request.idempotency_key = Some(operation.operation_id.clone());
                }
                let response = match self.create_charge(provider, request).await {
                    Ok(response) => response,
                    Err(err) => {
                        let _ = self
                            .fail_workflow_side_effect(operation, &err.to_string())
                            .await;
                        return Err(err);
                    }
                };
                let response_json = serde_json::to_value(&response)
                    .map_err(|e| WorkflowError::Other(e.to_string()))?;
                self.complete_workflow_side_effect(operation, Some(&response_json))
                    .await?;
                Ok(response)
            }
            WorkflowSideEffectStatus::AlreadyCompleted {
                result: Some(result),
            } => serde_json::from_value(result).map_err(|e| {
                WorkflowError::Other(format!(
                    "Workflow side effect '{}' stored an invalid charge result: {e}",
                    operation.operation_id
                ))
            }),
            WorkflowSideEffectStatus::AlreadyCompleted { result: None } => {
                Err(WorkflowError::Other(format!(
                    "Workflow side effect '{}' completed without a stored charge result",
                    operation.operation_id
                )))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum StepOutcome {
    Continue,
    Paused(StepPause),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StepPause {
    frames: Vec<WorkflowCursorFrame>,
    wait: WorkflowPendingWait,
}

struct RuntimeGuard {
    lease: Option<WorkflowLease>,
    operation: Option<WorkflowOperation>,
}

enum RuntimeEntry {
    Active(RuntimeGuard),
    Completed(String),
}

#[derive(Debug, Clone)]
enum StepListCursorKind {
    Steps,
    Branch {
        selection: WorkflowBranchCursorSelection,
    },
    ForEach {
        item_index: usize,
        item: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunMode<'a> {
    Normal,
    EventResume { event: &'a str },
}

const FOR_EACH_ITEM_KEY: &str = "item";
const RESUME_EVENT_KEY: &str = "event";
const TIMEOUT_FALLBACK_KEY: &str = "__qail_timeout_fallback";
const RESERVED_CONTEXT_KEYS: &[&str] = &[FOR_EACH_ITEM_KEY, RESUME_EVENT_KEY, TIMEOUT_FALLBACK_KEY];

#[derive(Debug, Clone)]
struct StepExecutionScope<'a> {
    state: &'a str,
    path_prefix: Vec<WorkflowCursorFrame>,
    list_kind: StepListCursorKind,
    checkpoint_steps: bool,
    checkpoint_timeout: bool,
}

impl<'a> StepExecutionScope<'a> {
    fn new(state: &'a str, list_kind: StepListCursorKind, checkpoint_steps: bool) -> Self {
        Self {
            state,
            path_prefix: Vec::new(),
            list_kind,
            checkpoint_steps,
            checkpoint_timeout: false,
        }
    }

    fn with_timeout_checkpoint(mut self) -> Self {
        self.checkpoint_timeout = true;
        self
    }

    fn child(&self, step_index: usize, list_kind: StepListCursorKind) -> Self {
        Self {
            state: self.state,
            path_prefix: cursor_frames_for_index(&self.path_prefix, &self.list_kind, step_index),
            list_kind,
            checkpoint_steps: self.checkpoint_steps,
            checkpoint_timeout: self.checkpoint_timeout,
        }
    }
}

impl RuntimeGuard {
    async fn enter<E: WorkflowExecutor>(
        executor: &E,
        workflow_name: &str,
        workflow_id: &str,
        kind: WorkflowOperationKind,
        options: WorkflowRunOptions,
    ) -> Result<RuntimeEntry, WorkflowError> {
        let lease_options = match options.lease {
            Some(lease_options) => {
                ensure_definition_text(&lease_options.owner, "Workflow lease owner")?;
                if lease_options.ttl.is_zero() {
                    return Err(WorkflowError::Other(
                        "Workflow lease TTL must be greater than zero".to_string(),
                    ));
                }
                Some(lease_options)
            }
            None => None,
        };

        let operation = match options.idempotency_key {
            Some(idempotency_key) => {
                ensure_definition_text(&idempotency_key, "Workflow idempotency key")?;
                let operation = WorkflowOperation {
                    workflow_name: workflow_name.to_string(),
                    workflow_id: workflow_id.to_string(),
                    idempotency_key,
                    kind: kind.clone(),
                };
                let operation_status = match executor.begin_workflow_operation(&operation).await {
                    Ok(status) => status,
                    Err(err) => return Err(err),
                };
                match operation_status {
                    WorkflowOperationStatus::Started => Some(operation),
                    WorkflowOperationStatus::InProgress => {
                        return Err(WorkflowError::Other(format!(
                            "Workflow operation '{}' is already in progress",
                            operation.idempotency_key
                        )));
                    }
                    WorkflowOperationStatus::Completed { state } => {
                        ensure_definition_text(&state, "Workflow completed operation state")?;
                        return Ok(RuntimeEntry::Completed(state));
                    }
                }
            }
            None => None,
        };

        let lease = lease_options.map(|lease_options| WorkflowLease {
            workflow_id: workflow_id.to_string(),
            owner: runtime_lease_owner(
                &lease_options.owner,
                workflow_name,
                workflow_id,
                &kind,
                operation
                    .as_ref()
                    .map(|operation| operation.idempotency_key.as_str()),
                Utc::now(),
            ),
            ttl: lease_options.ttl,
        });

        let lease = match lease {
            Some(lease) => match executor.acquire_workflow_lease(&lease).await {
                Ok(true) => Some(lease),
                Ok(false) => {
                    let error = format!("Workflow '{}' is already locked", workflow_id);
                    if let Some(operation) = &operation {
                        let _ = executor.fail_workflow_operation(operation, &error).await;
                    }
                    return Err(WorkflowError::Other(error));
                }
                Err(err) => {
                    if let Some(operation) = &operation {
                        let _ = executor
                            .fail_workflow_operation(operation, &err.to_string())
                            .await;
                    }
                    return Err(err);
                }
            },
            None => None,
        };

        Ok(RuntimeEntry::Active(Self { lease, operation }))
    }

    async fn finish<E: WorkflowExecutor>(
        self,
        executor: &E,
        result: &Result<String, WorkflowError>,
    ) -> Result<(), WorkflowError> {
        let operation_result = match &self.operation {
            Some(operation) => match result {
                Ok(state) => executor.complete_workflow_operation(operation, state).await,
                Err(err) => {
                    executor
                        .fail_workflow_operation(operation, &err.to_string())
                        .await
                }
            },
            None => Ok(()),
        };

        let release_result = match &self.lease {
            Some(lease) => executor.release_workflow_lease(lease).await,
            None => Ok(()),
        };

        match (operation_result, release_result) {
            (Err(err), _) => Err(err),
            (Ok(()), Err(err)) => Err(err),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

fn runtime_lease_owner(
    owner: &str,
    workflow_name: &str,
    workflow_id: &str,
    kind: &WorkflowOperationKind,
    idempotency_key: Option<&str>,
    acquired_at: DateTime<Utc>,
) -> String {
    serde_json::json!([
        "qail-workflow-lease",
        1,
        owner,
        workflow_name,
        workflow_id,
        operation_kind_lease_key(kind),
        idempotency_key,
        acquired_at.to_rfc3339_opts(SecondsFormat::Micros, true)
    ])
    .to_string()
}

fn operation_kind_lease_key(kind: &WorkflowOperationKind) -> serde_json::Value {
    match kind {
        WorkflowOperationKind::Run => serde_json::json!(["run"]),
        WorkflowOperationKind::Resume { event } => serde_json::json!(["resume", event]),
        WorkflowOperationKind::Timeout => serde_json::json!(["timeout"]),
    }
}

async fn finish_runtime_operation<E: WorkflowExecutor>(
    executor: &E,
    guard: RuntimeGuard,
    result: Result<String, WorkflowError>,
) -> Result<String, WorkflowError> {
    let finish_result = guard.finish(executor, &result).await;
    match (result, finish_result) {
        (Ok(state), Ok(())) => Ok(state),
        (Ok(_), Err(err)) => Err(err),
        (Err(err), Ok(())) | (Err(err), Err(_)) => Err(err),
    }
}

fn invalid_cursor(message: impl Into<String>) -> WorkflowError {
    WorkflowError::Other(format!(
        "Invalid workflow resume cursor: {}",
        message.into()
    ))
}

fn set_timeout_fallback(
    ctx: &mut WorkflowContext,
    wait: &WorkflowPendingWait,
) -> Result<(), WorkflowError> {
    let value = serde_json::to_value(wait)
        .map_err(|e| WorkflowError::Other(format!("Failed to serialize timeout cursor: {e}")))?;
    ctx.set(TIMEOUT_FALLBACK_KEY, value);
    Ok(())
}

fn timeout_fallback_from_context(
    ctx: &WorkflowContext,
) -> Result<Option<WorkflowPendingWait>, WorkflowError> {
    let Some(value) = ctx.get(TIMEOUT_FALLBACK_KEY) else {
        return Ok(None);
    };
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|e| invalid_cursor(format!("timeout fallback metadata is invalid: {e}")))
}

fn clear_timeout_fallback(ctx: &mut WorkflowContext) {
    if ctx.data.remove(TIMEOUT_FALLBACK_KEY).is_some() {
        ctx.updated_at = Utc::now();
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn ensure_no_child_cursor(
    step_name: &str,
    cursor_frames: &[WorkflowCursorFrame],
) -> Result<(), WorkflowError> {
    if cursor_frames.is_empty() {
        Ok(())
    } else {
        Err(invalid_cursor(format!(
            "{step_name} cannot resume nested cursor frames"
        )))
    }
}

fn ensure_step_position(
    step: &WorkflowStep,
    idx: usize,
    step_count: usize,
) -> Result<(), WorkflowError> {
    if matches!(step, WorkflowStep::Transition { .. }) && idx + 1 < step_count {
        return Err(WorkflowError::Other(
            "Transition steps must be the final step in their block; move follow-up work before the Transition or into the target state's transition".to_string(),
        ));
    }
    Ok(())
}

fn ensure_wait_event_name(event: &str) -> Result<(), WorkflowError> {
    if event.trim().is_empty() {
        return Err(WorkflowError::Other(
            "Wait event name must not be empty".to_string(),
        ));
    }
    if event.trim() != event {
        return Err(WorkflowError::Other(
            "Wait event name must not have leading or trailing whitespace".to_string(),
        ));
    }
    Ok(())
}

fn ensure_definition_text(value: &str, usage: &str) -> Result<(), WorkflowError> {
    if value.trim().is_empty() {
        return Err(WorkflowError::Other(format!("{usage} must not be empty")));
    }
    if value.trim() != value {
        return Err(WorkflowError::Other(format!(
            "{usage} must not have leading or trailing whitespace"
        )));
    }
    Ok(())
}

fn validate_workflow_context_identity(ctx: &WorkflowContext) -> Result<(), WorkflowError> {
    ensure_definition_text(&ctx.workflow_id, "Workflow id")?;
    ensure_definition_text(&ctx.current_state, "Workflow current state")?;
    Ok(())
}

fn ensure_user_context_key(key: &str, usage: &str) -> Result<(), WorkflowError> {
    ensure_definition_text(key, usage)?;
    if key.contains('.') {
        return Err(WorkflowError::Other(format!(
            "Workflow {usage} must be a top-level context key; dot notation is only supported for lookups"
        )));
    }
    if RESERVED_CONTEXT_KEYS.contains(&key) {
        return Err(WorkflowError::Other(format!(
            "Workflow {usage} uses reserved context key '{key}'"
        )));
    }
    Ok(())
}

fn ensure_context_lookup_key(key: &str, usage: &str) -> Result<(), WorkflowError> {
    ensure_definition_text(key, usage)?;
    if key.split('.').any(str::is_empty) {
        return Err(WorkflowError::Other(format!(
            "{usage} must not contain empty dot-notation path segments"
        )));
    }
    Ok(())
}

fn ensure_optional_user_context_key(
    key: Option<&String>,
    usage: &str,
) -> Result<(), WorkflowError> {
    if let Some(key) = key {
        ensure_user_context_key(key, usage)?;
    }
    Ok(())
}

fn ensure_cursor_has_frames(cursor: &WorkflowCursor) -> Result<(), WorkflowError> {
    if cursor.frames.is_empty() {
        return Err(invalid_cursor("resume cursor has no frames"));
    }
    Ok(())
}

fn ensure_unique_branch_values(
    condition_key: &str,
    branches: &[(String, Vec<WorkflowStep>)],
) -> Result<(), WorkflowError> {
    let mut seen = std::collections::HashSet::new();
    for (branch_value, _) in branches {
        if !seen.insert(branch_value.as_str()) {
            return Err(WorkflowError::Other(format!(
                "Ambiguous workflow branch for '{condition_key}': duplicate value '{branch_value}'"
            )));
        }
    }
    Ok(())
}

fn ensure_unique_branch_conditions(
    condition_key: &str,
    branches: &[(WorkflowBranchCondition, Vec<WorkflowStep>)],
) -> Result<(), WorkflowError> {
    let mut seen = std::collections::HashSet::new();
    for (condition, _) in branches {
        validate_branch_condition(condition_key, condition)?;
        if !seen.insert(condition) {
            return Err(WorkflowError::Other(format!(
                "Ambiguous workflow branch for '{condition_key}': duplicate condition '{condition:?}'"
            )));
        }
    }
    Ok(())
}

fn validate_branch_condition(
    condition_key: &str,
    condition: &WorkflowBranchCondition,
) -> Result<(), WorkflowError> {
    match condition {
        WorkflowBranchCondition::OneOf(expected_values) if expected_values.is_empty() => {
            Err(WorkflowError::Other(format!(
                "Ambiguous workflow branch for '{condition_key}': OneOf condition must include at least one value"
            )))
        }
        WorkflowBranchCondition::StringContains(needle) if needle.is_empty() => {
            Err(WorkflowError::Other(format!(
                "Ambiguous workflow branch for '{condition_key}': StringContains condition must not be empty"
            )))
        }
        _ => Ok(()),
    }
}

fn branch_condition_matches(condition: &WorkflowBranchCondition, value: Option<&Value>) -> bool {
    match condition {
        WorkflowBranchCondition::Exists => value.is_some(),
        WorkflowBranchCondition::Missing => value.is_none(),
        WorkflowBranchCondition::Null => matches!(value, Some(Value::Null)),
        WorkflowBranchCondition::Bool(expected) => {
            value.and_then(Value::as_bool) == Some(*expected)
        }
        WorkflowBranchCondition::Equals(expected) => {
            value.map(branch_condition_text).as_deref() == Some(expected.as_str())
        }
        WorkflowBranchCondition::NotEquals(expected) => value
            .map(branch_condition_text)
            .is_some_and(|actual| actual != *expected),
        WorkflowBranchCondition::OneOf(expected_values) => value
            .map(branch_condition_text)
            .is_some_and(|actual| expected_values.iter().any(|expected| expected == &actual)),
        WorkflowBranchCondition::NumberGt(expected) => value
            .and_then(|value| branch_condition_number_cmp(value, *expected))
            .is_some_and(|ordering| ordering == Ordering::Greater),
        WorkflowBranchCondition::NumberGte(expected) => value
            .and_then(|value| branch_condition_number_cmp(value, *expected))
            .is_some_and(|ordering| ordering != Ordering::Less),
        WorkflowBranchCondition::NumberLt(expected) => value
            .and_then(|value| branch_condition_number_cmp(value, *expected))
            .is_some_and(|ordering| ordering == Ordering::Less),
        WorkflowBranchCondition::NumberLte(expected) => value
            .and_then(|value| branch_condition_number_cmp(value, *expected))
            .is_some_and(|ordering| ordering != Ordering::Greater),
        WorkflowBranchCondition::StringContains(needle) => value
            .map(branch_condition_text)
            .is_some_and(|actual| actual.contains(needle)),
    }
}

fn branch_condition_text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}

fn branch_condition_number_cmp(value: &Value, expected: i64) -> Option<Ordering> {
    let Value::Number(number) = value else {
        return None;
    };

    if let Some(actual) = number.as_i64() {
        return Some(actual.cmp(&expected));
    }

    if let Some(actual) = number.as_u64() {
        return Some(if expected < 0 {
            Ordering::Greater
        } else {
            actual.cmp(&(expected as u64))
        });
    }

    let actual = number.as_f64()?;
    actual.partial_cmp(&(expected as f64))
}

fn find_single_transition<'a>(
    definition: &'a WorkflowDefinition,
    state: &str,
) -> Result<Option<&'a StateTransition>, WorkflowError> {
    let mut matches = definition.transitions.iter().filter(|t| t.from == state);
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        let count = definition.transitions_from(state).len();
        return Err(WorkflowError::Other(format!(
            "Ambiguous workflow definition '{}': state '{state}' has {count} outgoing transitions; use a Branch step or split states explicitly",
            definition.name
        )));
    }
    Ok(Some(first))
}

fn validate_workflow_definition(definition: &WorkflowDefinition) -> Result<(), WorkflowError> {
    ensure_definition_text(&definition.name, "Workflow definition name")?;
    ensure_definition_text(&definition.initial_state, "Workflow initial state")?;
    if let Some(version) = &definition.version {
        ensure_definition_text(version, "Workflow definition version")?;
    }

    let mut seen_states = std::collections::HashMap::<&str, usize>::new();
    for transition in &definition.transitions {
        ensure_definition_text(&transition.from, "Workflow transition source state")?;
        ensure_definition_text(&transition.to, "Workflow transition target state")?;
        *seen_states.entry(&transition.from).or_default() += 1;
        validate_workflow_steps(&transition.steps)?;
    }

    if let Some((state, count)) = seen_states.into_iter().find(|(_, count)| *count > 1) {
        return Err(WorkflowError::Other(format!(
            "Ambiguous workflow definition '{}': state '{state}' has {count} outgoing transitions; use a Branch step or split states explicitly",
            definition.name
        )));
    }

    Ok(())
}

fn ensure_context_definition(
    ctx: &mut WorkflowContext,
    definition: &WorkflowDefinition,
) -> Result<(), WorkflowError> {
    if let Some(context_name) = &ctx.definition_name
        && context_name != &definition.name
    {
        return Err(WorkflowError::Other(format!(
            "Workflow context '{}' belongs to definition '{context_name}', not '{}'",
            ctx.workflow_id, definition.name
        )));
    }

    if let Some(context_version) = &ctx.definition_version
        && Some(context_version) != definition.version.as_ref()
    {
        return Err(WorkflowError::Other(format!(
            "Workflow context '{}' uses definition version '{}', not '{}'",
            ctx.workflow_id,
            context_version,
            definition.version.as_deref().unwrap_or("<unversioned>")
        )));
    }

    if ctx.definition_name.is_none() {
        ctx.definition_name = Some(definition.name.clone());
        ctx.updated_at = Utc::now();
    }
    if ctx.definition_version.is_none()
        && let Some(version) = &definition.version
    {
        ctx.definition_version = Some(version.clone());
        ctx.updated_at = Utc::now();
    }

    Ok(())
}

fn validate_workflow_steps(steps: &[WorkflowStep]) -> Result<(), WorkflowError> {
    for (idx, step) in steps.iter().enumerate() {
        ensure_step_position(step, idx, steps.len())?;
        match step {
            WorkflowStep::Query { cmd_json, store_as } => {
                normalize_query_wire_for_execution(cmd_json)?;
                ensure_optional_user_context_key(store_as.as_ref(), "Query store_as")?;
            }
            WorkflowStep::Wait {
                event, on_timeout, ..
            } => {
                ensure_wait_event_name(event)?;
                if steps_contain_wait(on_timeout) {
                    return Err(WorkflowError::Other(
                        "Wait steps inside on_timeout fallback are not supported".to_string(),
                    ));
                }
                validate_workflow_steps(on_timeout)?;
            }
            WorkflowStep::Branch {
                condition_key,
                branches,
                default,
            } => {
                ensure_context_lookup_key(condition_key, "Branch condition_key")?;
                ensure_unique_branch_values(condition_key, branches)?;
                for (_, branch_steps) in branches {
                    validate_workflow_steps(branch_steps)?;
                }
                validate_workflow_steps(default)?;
            }
            WorkflowStep::BranchWhen {
                condition_key,
                branches,
                default,
            } => {
                ensure_context_lookup_key(condition_key, "BranchWhen condition_key")?;
                ensure_unique_branch_conditions(condition_key, branches)?;
                for (_, branch_steps) in branches {
                    validate_workflow_steps(branch_steps)?;
                }
                validate_workflow_steps(default)?;
            }
            WorkflowStep::ForEach { list_key, steps } => {
                ensure_context_lookup_key(list_key, "ForEach list_key")?;
                validate_workflow_steps(steps)?;
            }
            WorkflowStep::Charge {
                amount_key,
                reference_key,
                description_key,
                payment_method_key,
                order_origin_key,
                store_as,
                ..
            } => {
                ensure_context_lookup_key(amount_key, "Charge amount_key")?;
                ensure_context_lookup_key(reference_key, "Charge reference_key")?;
                if let Some(description_key) = description_key {
                    ensure_context_lookup_key(description_key, "Charge description_key")?;
                }
                if let Some(payment_method_key) = payment_method_key {
                    ensure_context_lookup_key(payment_method_key, "Charge payment_method_key")?;
                }
                if let Some(order_origin_key) = order_origin_key {
                    ensure_context_lookup_key(order_origin_key, "Charge order_origin_key")?;
                }
                ensure_optional_user_context_key(store_as.as_ref(), "Charge store_as")?;
            }
            WorkflowStep::Notify {
                template,
                recipient_key,
                payload_key,
                ..
            } => {
                ensure_definition_text(template, "Notify template")?;
                ensure_context_lookup_key(recipient_key, "Notify recipient_key")?;
                if let Some(payload_key) = payload_key {
                    ensure_context_lookup_key(payload_key, "Notify payload_key")?;
                }
            }
            WorkflowStep::Transition { to } => {
                ensure_definition_text(to, "Transition target state")?;
            }
            WorkflowStep::Log { .. } => {}
        }
    }

    Ok(())
}

fn deadline_from_timeout(timeout: &std::time::Duration) -> Result<DateTime<Utc>, WorkflowError> {
    let timeout = chrono::Duration::from_std(*timeout).map_err(|_| {
        WorkflowError::Other("Wait timeout duration is too large to represent".to_string())
    })?;
    Utc::now()
        .checked_add_signed(timeout)
        .ok_or_else(|| WorkflowError::Other("Wait timeout deadline overflowed".to_string()))
}

fn cursor_frame_for_index(kind: &StepListCursorKind, index: usize) -> WorkflowCursorFrame {
    match kind {
        StepListCursorKind::Steps => WorkflowCursorFrame::Steps { index },
        StepListCursorKind::Branch { selection } => WorkflowCursorFrame::Branch {
            selection: selection.clone(),
            index,
        },
        StepListCursorKind::ForEach { item_index, item } => WorkflowCursorFrame::ForEachItem {
            item_index: *item_index,
            index,
            item: item.clone(),
        },
    }
}

fn cursor_frames_for_index(
    path_prefix: &[WorkflowCursorFrame],
    kind: &StepListCursorKind,
    index: usize,
) -> Vec<WorkflowCursorFrame> {
    let mut frames = Vec::with_capacity(path_prefix.len() + 1);
    frames.extend_from_slice(path_prefix);
    frames.push(cursor_frame_for_index(kind, index));
    frames
}

async fn checkpoint_cursor<E: WorkflowExecutor>(
    executor: &E,
    ctx: &mut WorkflowContext,
    state: &str,
    frames: Vec<WorkflowCursorFrame>,
    wait: Option<WorkflowPendingWait>,
    timeout_fallback: bool,
) -> Result<(), WorkflowError> {
    if !timeout_fallback {
        clear_timeout_fallback(ctx);
    }
    let wait = if timeout_fallback && wait.is_none() {
        timeout_fallback_from_context(ctx)?
