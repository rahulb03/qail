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
