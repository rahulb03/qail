//! Qdrant REST/JSON protocol encoding.
//!
//! This module handles encoding QAIL AST to Qdrant's REST API JSON format.
//! Using JSON instead of gRPC for simplicity and portability.

use crate::error::QdrantResult;
use crate::point::{PayloadValue, Point, PointId, ScoredPoint};
use serde_json::{Value as JsonValue, json};

fn serialize_json_request(request: &JsonValue) -> Vec<u8> {
    match serde_json::to_vec(request) {
        Ok(bytes) => bytes,
        Err(err) => {
            encode_error_request(&format!("failed to serialize Qdrant JSON request: {err}"))
        }
    }
}

fn encode_error_request(message: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({ "error": message }))
        .unwrap_or_else(|_| b"{\"error\":\"failed to encode Qdrant JSON error\"}".to_vec())
}

fn vector_to_json(values: &[f32], label: &str) -> Result<JsonValue, String> {
    if values.is_empty() {
        return Err(format!("Qdrant {label} vector must not be empty"));
    }
    let mut json_values = Vec::with_capacity(values.len());
    for (idx, value) in values.iter().enumerate() {
        if !value.is_finite() {
            return Err(format!(
                "Qdrant {label} contains non-finite vector value at index {idx}: {value}"
            ));
        }
        json_values.push(json!(value));
    }
    Ok(JsonValue::Array(json_values))
}

fn ensure_positive_limit(limit: u64, label: &str) -> Result<(), String> {
    if limit == 0 {
        return Err(format!("Qdrant {label} limit must be greater than zero"));
    }
    Ok(())
}

fn ensure_named_vector_name(name: &str, label: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err(format!("Qdrant {label} vector name must not be empty"));
    }
    Ok(())
}

fn ensure_payload_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("Qdrant payload field name must not be empty".to_string());
    }
    Ok(())
}

fn ensure_point_id(id: &PointId, label: &str) -> Result<(), String> {
    match id {
        PointId::Num(_) => Ok(()),
        PointId::Uuid(s) if s.trim().is_empty() => {
            Err(format!("Qdrant {label} point id must not be empty"))
        }
        PointId::Uuid(_) => Ok(()),
    }
}

fn canonical_distance(distance: &str) -> Result<&'static str, String> {
    match distance.trim().to_ascii_lowercase().as_str() {
        "cosine" => Ok("Cosine"),
        "euclidean" => Ok("Euclidean"),
        "dot" => Ok("Dot"),
        _ => Err(format!("Unsupported Qdrant distance metric: {distance}")),
    }
}

fn optional_threshold_to_json(value: Option<f32>) -> Result<Option<JsonValue>, String> {
    match value {
        Some(value) if !value.is_finite() => Err(format!(
            "Qdrant score threshold must be finite, got {value}"
        )),
        Some(value) => Ok(Some(json!(value))),
        None => Ok(None),
    }
}

/// Encode a vector search request to JSON format.
///
/// Generates JSON for POST /collections/{collection}/points/search
///
/// Example output:
/// ```json
/// {
///   "vector": [0.1, 0.2, 0.3],
///   "limit": 10,
///   "offset": 0,
///   "with_payload": true,
///   "filter": { ... }
/// }
/// ```
pub fn encode_search_request(
    vector: &[f32],
    limit: u64,
    offset: Option<u64>,
    score_threshold: Option<f32>,
    with_vector: bool,
) -> Vec<u8> {
    if let Err(err) = ensure_positive_limit(limit, "search") {
        return encode_error_request(&err);
    }
    let vector = match vector_to_json(vector, "search request") {
        Ok(vector) => vector,
        Err(err) => return encode_error_request(&err),
    };
    let mut request = json!({
        "vector": vector,
        "limit": limit,
        "with_payload": true,
        "with_vector": with_vector,
    });

    if let Some(off) = offset {
        request["offset"] = json!(off);
    }

    let score_threshold = match optional_threshold_to_json(score_threshold) {
        Ok(score_threshold) => score_threshold,
        Err(err) => return encode_error_request(&err),
    };
    if let Some(threshold) = score_threshold {
