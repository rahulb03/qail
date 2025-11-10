//! Workflow execution context — carries data between steps.
//!
//! The context is a typed key-value bag that steps read from and write to.
//! Query results are stored here, and Notify steps resolve recipient
//! addresses from context keys.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::step::WorkflowStep;

/// Workflow execution context.
///
/// Persisted between steps so workflows survive process restarts.
/// Each step can read from and write to the context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowContext {
    /// Unique identifier for this workflow instance
    pub workflow_id: String,
    /// Current state name
    pub current_state: String,
    /// Workflow definition name used by this context, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_name: Option<String>,
    /// Workflow definition version used by this context, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_version: Option<String>,
    /// Key-value data bag (query results, user inputs, etc.)
    pub data: HashMap<String, Value>,
    /// When this workflow instance was created
    pub created_at: DateTime<Utc>,
    /// When this context was last updated
    pub updated_at: DateTime<Utc>,
    /// Audit trail of state transitions
    pub history: Vec<StateChange>,
    /// Cursor used to resume inside nested workflow blocks after a Wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<WorkflowCursor>,
}

/// Persisted execution cursor for resuming after a Wait.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowCursor {
    /// State whose transition owns the cursor frames.
    pub state: String,
    /// Nested frame path to the next executable step.
    pub frames: Vec<WorkflowCursorFrame>,
    /// External event currently required before this cursor may resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WorkflowPendingWait>,
}

/// Persisted metadata for a paused Wait step.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowPendingWait {
    /// Event name required to resume this workflow.
    pub event: String,
    /// Wall-clock deadline after which timeout fallback is eligible.
    pub deadline_at: DateTime<Utc>,
    /// Steps to execute if the wait times out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_timeout: Vec<WorkflowStep>,
}

/// One level in a persisted workflow execution cursor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkflowCursorFrame {
    /// Top-level transition step list.
    Steps {
        /// Next top-level step index.
        index: usize,
    },
    /// Selected branch step list.
    Branch {
        /// Branch arm that was active when execution paused.
        selection: WorkflowBranchCursorSelection,
        /// Next step index inside the selected branch.
        index: usize,
    },
    /// Legacy active ForEach item step list.
    ///
    /// This variant remains deserializable for old persisted rows, but the
    /// engine refuses to resume it because it lacks an item snapshot.
    ForEach {
        /// Current array item index.
        item_index: usize,
        /// Next step index inside the item block.
        index: usize,
    },
    /// Active ForEach item step list with an item snapshot for drift checks.
    ///
    /// New workflow cursors use this variant so a paused workflow cannot resume
    /// on a different list item if the source array is reordered while waiting.
    ForEachItem {
        /// Current array item index.
        item_index: usize,
        /// Next step index inside the item block.
        index: usize,
        /// JSON item value observed when the cursor was created.
        item: Value,
    },
}

/// Persisted branch arm selection for workflow resume.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkflowBranchCursorSelection {
    /// A concrete branch index from `WorkflowStep::Branch::branches`.
    Branch(usize),
    /// The default branch arm.
    Default,
}

/// Record of a state transition for audit trail.
#[derive(Debug, Clone, Serialize, Deserialize)]
