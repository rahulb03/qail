//! Workflow steps — the composable building blocks of a workflow.
//!
//! Each step represents a single atomic action: execute a query,
//! send a notification, wait for an event, or branch on a condition.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::channel::ChannelKind;
use crate::payment::PaymentKind;

/// A branch predicate evaluated against one workflow context key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkflowBranchCondition {
    /// Text equality. Strings compare directly; other JSON values compare by JSON text.
    Equals(String),
    /// Text inequality. Missing context does not match.
    NotEquals(String),
    /// Text membership. Strings compare directly; other JSON values compare by JSON text.
    OneOf(Vec<String>),
    /// Context key exists.
    Exists,
    /// Context key does not exist.
    Missing,
    /// Context key is JSON null.
    Null,
    /// Context key is a boolean with this value.
    Bool(bool),
    /// Numeric comparison.
    NumberGt(i64),
    /// Numeric comparison.
    NumberGte(i64),
    /// Numeric comparison.
    NumberLt(i64),
    /// Numeric comparison.
    NumberLte(i64),
    /// Text contains a substring.
    StringContains(String),
}

/// A single step in a workflow execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkflowStep {
    /// Execute a QAIL query against the database.
    /// The `cmd_json` field stores QAIL wire text (`qail_core::wire::encode_cmd_text`).
    /// The `store_as` key saves the result into WorkflowContext for later steps.
    Query {
        /// QAIL command encoded in QAIL wire text.
        cmd_json: String,
        /// Optional key to store query results in context
        store_as: Option<String>,
    },

    /// Send a notification via a channel (WhatsApp, Email, SMS, Push).
    Notify {
        /// Which channel to send through
        channel: ChannelKind,
        /// Template name (e.g., "opportunity_alert", "booking_confirmed")
        template: String,
        /// Context key that resolves to the recipient address
        recipient_key: String,
        /// Optional extra payload (template variables)
        payload_key: Option<String>,
    },

    /// Wait for an external event (webhook callback, user action, timeout).
    Wait {
        /// Event key to listen for (matched against incoming webhook/callback)
        event: String,
        /// Maximum time to wait before triggering on_timeout
        timeout: Duration,
        /// Steps to execute if timeout is reached
        on_timeout: Vec<WorkflowStep>,
    },

    /// Conditional branching based on a context value.
    Branch {
        /// Context key to evaluate
        condition_key: String,
        /// Map of value → steps to execute
        branches: Vec<(String, Vec<WorkflowStep>)>,
        /// Default steps if no branch matches
        default: Vec<WorkflowStep>,
    },

    /// Conditional branching with richer predicates.
    BranchWhen {
        /// Context key to evaluate
        condition_key: String,
        /// Ordered predicates and steps. The first matching predicate is selected.
        branches: Vec<(WorkflowBranchCondition, Vec<WorkflowStep>)>,
        /// Default steps if no predicate matches
        default: Vec<WorkflowStep>,
    },

    /// Execute steps for each item in a context list.
    ForEach {
        /// Context key containing a JSON array
        list_key: String,
        /// Steps to execute per item (item available as "item" in context)
        steps: Vec<WorkflowStep>,
    },

    /// Transition to a new workflow state.
    Transition {
        /// Target state name
        to: String,
    },

    /// Log a message (useful for debugging/audit trails).
    Log {
        /// Message template (can reference context keys with {key})
        message: String,
    },

    /// Create a payment charge via a payment provider.
    ///
    /// Resolves amount and reference from context, calls the provider,
    /// and stores a redacted `PaymentDisplay` in context for downstream steps.
    Charge {
        /// Which payment provider to use
        provider: PaymentKind,
        /// Context key that resolves to the charge amount (i64)
        amount_key: String,
        /// Context key that resolves to the reference ID (string)
        reference_key: String,
        /// Optional context key for description
        description_key: Option<String>,
        /// Optional context key for payment method override
        payment_method_key: Option<String>,
        /// Optional context key for the order origin (`whatsapp`, `mcp`, `web`, `ios_app`, `android_app`, or `api`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        order_origin_key: Option<String>,
        /// Optional key to store redacted payment display details in context
        store_as: Option<String>,
    },
}

impl WorkflowStep {
    /// Create a Query step from a Qail command.
