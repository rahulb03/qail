use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use crate::config::parse_config_yaml;
use crate::policy::OperationType;

use super::delivery::deliver_webhook;
use super::outbox::{
    OutboxEventInsert, ensure_outbox_schema, insert_outbox_event, spawn_outbox_worker,
};
use super::{EventTrigger, WebhookData, WebhookPayload, normalize_trigger};

/// The event trigger engine — holds all registered triggers
/// and provides the `fire` method for mutation handlers.
#[derive(Debug)]
pub struct EventTriggerEngine {
    triggers: Vec<EventTrigger>,
    /// Shared HTTP client (reuses connections)
    client: Option<Arc<reqwest::Client>>,
    /// SECURITY: Bounded concurrency semaphore to prevent DoS from burst writes.
    /// Limits max in-flight webhook deliveries.
    webhook_semaphore: Arc<tokio::sync::Semaphore>,
}

pub(super) fn try_acquire_webhook_permit(
    sem: &Arc<tokio::sync::Semaphore>,
    trigger_name: &str,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    match Arc::clone(sem).try_acquire_owned() {
        Ok(permit) => Some(permit),
        Err(_) => {
            tracing::warn!(
                trigger = %trigger_name,
                "Webhook dropped: concurrency limit reached"
            );
            None
        }
    }
}

impl Default for EventTriggerEngine {
    fn default() -> Self {
        Self {
            triggers: Vec::new(),
            client: None,
            webhook_semaphore: Arc::new(tokio::sync::Semaphore::new(512)),
        }
    }
}

impl EventTriggerEngine {
    fn add_validated_trigger(&mut self, trigger: EventTrigger) {
        tracing::info!(
            "Event trigger registered: {} on {}.{:?} → {}",
            trigger.name,
            trigger.table,
            trigger.operations,
            trigger.webhook_url
        );
        self.triggers.push(trigger);
    }

    /// Create a new event trigger engine with a shared HTTP client.
    pub fn new() -> Self {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            // SECURITY: Disable redirects to prevent SSRF bypass via 301/302
            // to private/internal targets after DNS validation.
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(client) => Some(Arc::new(client)),
            Err(err) => {
                tracing::error!(
                    error = %err,
                    "Failed to build webhook HTTP client; event delivery disabled"
                );
                None
            }
        };

        Self {
            triggers: Vec::new(),
            client,
            webhook_semaphore: Arc::new(tokio::sync::Semaphore::new(512)),
        }
    }

    /// Register a trigger
    pub fn add_trigger(&mut self, trigger: EventTrigger) {
        match normalize_trigger(trigger) {
            Ok(valid) => self.add_validated_trigger(valid),
            Err(e) => {
                tracing::error!("Event trigger rejected: {}", e);
            }
        }
    }

    /// Load triggers from a YAML file
    pub fn load_from_file(&mut self, path: &str) -> Result<(), String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read event triggers file: {}", e))?;

        let triggers: Vec<EventTrigger> = parse_config_yaml(&content)
            .map_err(|e| format!("Failed to parse event triggers: {}", e))?;

        for trigger in triggers {
            let valid = normalize_trigger(trigger)?;
            self.add_validated_trigger(valid);
        }
        Ok(())
    }

    /// Get triggers matching a specific table and operation
    pub fn triggers_for(&self, table: &str, op: &OperationType) -> Vec<&EventTrigger> {
        self.triggers
            .iter()
            .filter(|t| t.enabled && t.table == table && t.operations.contains(op))
            .collect()
    }

    /// Return whether any enabled mutation trigger is registered.
    pub fn has_enabled_mutation_triggers(&self) -> bool {
        self.triggers.iter().any(|trigger| {
            trigger.enabled
                && trigger.operations.iter().any(|op| {
                    matches!(
                        op,
                        OperationType::Create | OperationType::Update | OperationType::Delete
                    )
                })
        })
    }

    /// Create the durable webhook outbox table if event delivery is configured.
    pub async fn ensure_durable_outbox(
        &self,
        pool: &qail_pg::PgPool,
    ) -> Result<(), qail_pg::PgError> {
        if self.has_enabled_mutation_triggers() {
            ensure_outbox_schema(pool).await?;
        }
        Ok(())
    }

    /// Start the background outbox dispatcher.
