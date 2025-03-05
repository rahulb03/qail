use super::*;
use std::sync::Arc;

fn base_trigger() -> EventTrigger {
    EventTrigger {
        name: "t".to_string(),
        table: "orders".to_string(),
        operations: vec![OperationType::Create],
        webhook_url: "https://example.com/hook".to_string(),
        headers: HashMap::new(),
        retry_count: 3,
        enabled: true,
    }
}

#[test]
fn test_trigger_matching() {
    let mut engine = EventTriggerEngine::default();
    engine.add_trigger(EventTrigger {
        name: "order_created".to_string(),
        table: "orders".to_string(),
        operations: vec![OperationType::Create],
        webhook_url: "https://example.com/hook".to_string(),
        headers: HashMap::new(),
        retry_count: 3,
        enabled: true,
    });
    engine.add_trigger(EventTrigger {
        name: "order_any".to_string(),
        table: "orders".to_string(),
        operations: vec![
            OperationType::Create,
            OperationType::Update,
            OperationType::Delete,
        ],
        webhook_url: "https://example.com/hook2".to_string(),
        headers: HashMap::new(),
        retry_count: 1,
        enabled: true,
    });
    engine.add_trigger(EventTrigger {
        name: "user_deleted".to_string(),
        table: "users".to_string(),
        operations: vec![OperationType::Delete],
        webhook_url: "https://example.com/hook3".to_string(),
        headers: HashMap::new(),
        retry_count: 2,
        enabled: false, // disabled
    });

    // INSERT on orders → matches order_created + order_any
    let matches = engine.triggers_for("orders", &OperationType::Create);
    assert_eq!(matches.len(), 2);

    // UPDATE on orders → matches order_any only
    let matches = engine.triggers_for("orders", &OperationType::Update);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].name, "order_any");

    // DELETE on users → disabled trigger, no match
    let matches = engine.triggers_for("users", &OperationType::Delete);
    assert_eq!(matches.len(), 0);

    // INSERT on users → no trigger defined
    let matches = engine.triggers_for("users", &OperationType::Create);
    assert_eq!(matches.len(), 0);
}

#[test]
fn test_webhook_payload_serialization() {
    let payload = WebhookPayload {
        trigger: "order_created".to_string(),
        table: "orders".to_string(),
        operation: "INSERT".to_string(),
        data: WebhookData {
            new: Some(serde_json::json!({"id": 1, "total": 100})),
            old: None,
        },
        timestamp: "2026-01-01T00:00:00Z".to_string(),
    };

    let json = serde_json::to_string(&payload).unwrap();
    assert!(json.contains("order_created"));
    assert!(json.contains("INSERT"));
    assert!(!json.contains("\"old\"")); // skip_serializing_if = None
}

#[test]
fn normalize_trigger_clamps_retry_count() {
    let mut trigger = base_trigger();
    trigger.retry_count = MAX_WEBHOOK_RETRIES + 100;
    let normalized = normalize_trigger(trigger).expect("trigger should normalize");
    assert_eq!(normalized.retry_count, MAX_WEBHOOK_RETRIES);
}

#[test]
fn normalize_trigger_rejects_reserved_header() {
    let mut trigger = base_trigger();
    trigger
        .headers
        .insert("Content-Type".to_string(), "application/json".to_string());
    let err = normalize_trigger(trigger).expect_err("reserved header must be rejected");
    assert!(err.contains("reserved header"));
}

#[test]
fn normalize_trigger_rejects_invalid_header_name() {
    let mut trigger = base_trigger();
    trigger
        .headers
        .insert("bad header".to_string(), "x".to_string());
    let err = normalize_trigger(trigger).expect_err("invalid header name must be rejected");
    assert!(err.contains("invalid header name"));
}

#[test]
fn delivery_headers_fail_closed_on_invalid_or_reserved_values() {
    let mut headers = HashMap::new();
    headers.insert("x-api-key".to_string(), "secret".to_string());
