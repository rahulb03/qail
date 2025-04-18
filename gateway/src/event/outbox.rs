use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use qail_pg::{PgError, PgPool, PgRow, PooledConnection};

use super::delivery::{WebhookDeliveryResult, deliver_webhook_once, validate_delivery_headers};
use super::ssrf::validate_webhook_url;
use super::{MAX_WEBHOOK_RETRIES, WebhookPayload, retry_delay};

const OUTBOX_TABLE: &str = "qail_webhook_outbox";
const OUTBOX_BATCH_SIZE: usize = 16;
const OUTBOX_LOCK_STALE_SECS: u64 = 300;
const OUTBOX_POLL_SECS: u64 = 2;

#[derive(Debug)]
struct OutboxItem {
    id: String,
    trigger_name: String,
    webhook_url: String,
    headers: HashMap<String, String>,
    payload: WebhookPayload,
    retry_count: u32,
    attempts: u32,
    locked_at: String,
}

#[derive(Debug)]
struct MalformedOutboxItem {
    id: String,
    reason: String,
    locked_at: String,
}

pub(super) struct OutboxEventInsert<'a> {
    pub(super) trigger_name: &'a str,
    pub(super) table: &'a str,
    pub(super) operation: &'a str,
    pub(super) webhook_url: &'a str,
    pub(super) headers: &'a HashMap<String, String>,
    pub(super) payload: &'a WebhookPayload,
    pub(super) retry_count: u32,
}

pub(super) async fn ensure_outbox_schema(pool: &PgPool) -> Result<(), PgError> {
    let mut conn = pool.acquire_system().await?;
    let result = async {
        let pg_conn = conn.get_mut()?;
        pg_conn
            .execute_simple(
                r#"
CREATE TABLE IF NOT EXISTS qail_webhook_outbox (
    id text PRIMARY KEY,
    trigger_name text NOT NULL,
    table_name text NOT NULL,
    operation text NOT NULL,
    webhook_url text NOT NULL,
    headers jsonb NOT NULL DEFAULT '{}'::jsonb,
    payload jsonb NOT NULL,
    retry_count integer NOT NULL DEFAULT 3,
    status text NOT NULL DEFAULT 'pending',
    attempts integer NOT NULL DEFAULT 0,
    response_status integer,
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    locked_at timestamptz,
    delivered_at timestamptz
);
CREATE INDEX IF NOT EXISTS qail_webhook_outbox_due_idx
    ON qail_webhook_outbox (status, next_attempt_at, created_at);
"#,
            )
            .await
    }
    .await;

    match result {
        Ok(()) => conn.release_checked().await,
        Err(e) => {
            let _ = conn.rollback_and_release().await;
            Err(e)
        }
    }
}

pub(super) async fn insert_outbox_event(
    conn: &mut PooledConnection,
    event: OutboxEventInsert<'_>,
) -> Result<(), PgError> {
    let id = uuid::Uuid::new_v4().to_string();
    let headers_json = serde_json::to_string(event.headers)
        .map_err(|e| PgError::Encode(format!("webhook headers encode failed: {}", e)))?;
    let payload_json = serde_json::to_string(event.payload)
        .map_err(|e| PgError::Encode(format!("webhook payload encode failed: {}", e)))?;
    let retry_count = event.retry_count.min(MAX_WEBHOOK_RETRIES).to_string();

    let params = vec![
        Some(id.into_bytes()),
        Some(event.trigger_name.as_bytes().to_vec()),
        Some(event.table.as_bytes().to_vec()),
        Some(event.operation.as_bytes().to_vec()),
