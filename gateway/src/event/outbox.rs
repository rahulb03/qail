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
        Some(event.webhook_url.as_bytes().to_vec()),
        Some(headers_json.into_bytes()),
        Some(payload_json.into_bytes()),
        Some(retry_count.into_bytes()),
    ];

    conn.query_rows_with_params(
        r#"
INSERT INTO qail_webhook_outbox
    (id, trigger_name, table_name, operation, webhook_url, headers, payload, retry_count)
VALUES
    ($1, $2, $3, $4, $5, $6::jsonb, $7::jsonb, $8::int4)
RETURNING id
"#,
        &params,
    )
    .await?;

    Ok(())
}

pub(super) fn spawn_outbox_worker(
    pool: PgPool,
    client: Arc<reqwest::Client>,
    sem: Arc<tokio::sync::Semaphore>,
) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(OUTBOX_POLL_SECS));
        loop {
            interval.tick().await;
            let items = match claim_due_items(&pool).await {
                Ok(items) => items,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Webhook outbox claim failed"
                    );
                    continue;
                }
            };

            for item in items {
                let pool = pool.clone();
                let client = Arc::clone(&client);
                let sem = Arc::clone(&sem);
                tokio::spawn(async move {
                    deliver_claimed_item(pool, client, sem, item).await;
                });
            }
        }
    });
}

async fn claim_due_items(pool: &PgPool) -> Result<Vec<OutboxItem>, PgError> {
    let mut conn = pool.acquire_system().await?;
    let result = conn
        .query_rows_with_params(
            &format!(
                r#"
WITH claim AS (
    SELECT id
    FROM {OUTBOX_TABLE}
    WHERE status IN ('pending', 'retrying', 'delivering')
      AND next_attempt_at <= now()
      AND (locked_at IS NULL OR locked_at < now() - ($1::int4 * interval '1 second'))
    ORDER BY created_at
    LIMIT {OUTBOX_BATCH_SIZE}
    FOR UPDATE SKIP LOCKED
)
UPDATE {OUTBOX_TABLE} o
SET status = 'delivering',
    locked_at = now()
FROM claim
WHERE o.id = claim.id
RETURNING
    o.id,
    o.trigger_name,
    o.webhook_url,
    o.headers::text,
    o.payload::text,
    o.retry_count,
    o.attempts,
    o.locked_at::text
"#
            ),
            &[Some(OUTBOX_LOCK_STALE_SECS.to_string().into_bytes())],
        )
        .await;

    let rows = match result {
        Ok(rows) => {
            conn.release_checked().await?;
            rows
        }
        Err(e) => {
            let _ = conn.rollback_and_release().await;
            return Err(e);
        }
    };

    let mut items = Vec::with_capacity(rows.len());
    let mut malformed = Vec::new();
    for row in rows {
