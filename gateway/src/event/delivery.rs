use reqwest::header::{HeaderName, HeaderValue};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::ssrf::{reject_private_ip, validate_webhook_url};
use super::{
    MAX_WEBHOOK_HEADER_NAME_LEN, MAX_WEBHOOK_HEADER_VALUE_LEN, MAX_WEBHOOK_HEADERS,
    MAX_WEBHOOK_RETRIES, WebhookPayload, is_reserved_webhook_header, retry_delay,
};

#[derive(Debug, Clone)]
pub(super) struct WebhookDeliveryResult {
    pub success: bool,
    pub attempts: u32,
    pub response_status: Option<u16>,
    pub error: Option<String>,
}

impl WebhookDeliveryResult {
    fn success(response_status: u16, attempts: u32) -> Self {
        Self {
            success: true,
            attempts,
            response_status: Some(response_status),
            error: None,
        }
    }

    fn failure(response_status: Option<u16>, error: String, attempts: u32) -> Self {
        Self {
            success: false,
            attempts,
            response_status,
            error: Some(error),
        }
    }
}

pub(super) fn validate_delivery_headers(
    headers: &HashMap<String, String>,
) -> Result<Vec<(HeaderName, HeaderValue)>, String> {
    if headers.len() > MAX_WEBHOOK_HEADERS {
        return Err(format!(
            "too many headers ({} > {})",
            headers.len(),
            MAX_WEBHOOK_HEADERS
        ));
    }

    let mut validated = Vec::with_capacity(headers.len());
    for (key, value) in headers {
        let key_trimmed = key.trim();
        if key_trimmed.is_empty() {
            return Err("empty header name".to_string());
        }
        if key_trimmed.len() > MAX_WEBHOOK_HEADER_NAME_LEN {
            return Err(format!(
                "header '{}' exceeds max name length {}",
                key_trimmed, MAX_WEBHOOK_HEADER_NAME_LEN
            ));
        }
        if value.len() > MAX_WEBHOOK_HEADER_VALUE_LEN {
            return Err(format!(
                "header '{}' exceeds max value length {}",
                key_trimmed, MAX_WEBHOOK_HEADER_VALUE_LEN
            ));
        }

        let lower = key_trimmed.to_ascii_lowercase();
        if is_reserved_webhook_header(&lower) {
            return Err(format!("reserved header name '{}'", key_trimmed));
        }

        let header_name = HeaderName::from_bytes(key_trimmed.as_bytes())
            .map_err(|e| format!("invalid header name '{}': {}", key_trimmed, e))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|e| format!("invalid header value for '{}': {}", key_trimmed, e))?;
        validated.push((header_name, header_value));
    }
    Ok(validated)
}

/// Deliver webhook with exponential backoff retry.
pub(super) async fn deliver_webhook(
    client: Arc<reqwest::Client>,
    url: &str,
    headers: &HashMap<String, String>,
    payload: &WebhookPayload,
    max_retries: u32,
    trigger_name: &str,
) -> WebhookDeliveryResult {
    let capped_retries = max_retries.min(MAX_WEBHOOK_RETRIES);
    if max_retries > capped_retries {
        tracing::warn!(
            trigger = %trigger_name,
            requested = max_retries,
            capped = capped_retries,
            "Webhook retry_count exceeds runtime cap; clamping"
        );
    }

    let mut last = WebhookDeliveryResult::failure(None, "delivery not attempted".to_string(), 0);
    for attempt in 0..=capped_retries {
        if attempt > 0 {
            let delay = retry_delay(attempt);
            tracing::debug!(
                "Event trigger '{}': retry {} after {:?}",
                trigger_name,
                attempt,
                delay
            );
            tokio::time::sleep(delay).await;
        }

        let result =
            deliver_webhook_once(Arc::clone(&client), url, headers, payload, trigger_name).await;
        last = WebhookDeliveryResult {
            attempts: attempt + 1,
            ..result
        };
        if last.success {
            tracing::info!(
                "Event trigger '{}' delivered: {} -> {} (attempt {})",
                trigger_name,
                payload.table,
                url,
                attempt + 1,
            );
            return last;
        }
        if let Some(status) = last.response_status {
            tracing::warn!(
                "Event trigger '{}' got HTTP {}: {} (attempt {}/{})",
                trigger_name,
                status,
                url,
                attempt + 1,
                capped_retries + 1,
            );
        } else if let Some(error) = &last.error {
            tracing::warn!(
                "Event trigger '{}' failed: {} - {} (attempt {}/{})",
                trigger_name,
                url,
                error,
                attempt + 1,
                capped_retries + 1,
            );
        }
