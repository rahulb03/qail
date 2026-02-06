//! gRPC-based Qdrant driver with zero-copy encoding.
//!
//! This driver uses the proto_encoder for direct protobuf encoding
//! and grpc_transport for HTTP/2 communication, achieving performance
//! that matches or exceeds the official qdrant-client.

use bytes::BytesMut;
use qail_core::ast::Qail;

use crate::decoder;
use crate::encoder;
use crate::error::{QdrantError, QdrantResult};
use crate::point::{Payload, Point, PointId, ScoredPoint};
use crate::transport::GrpcClient;

fn encode_error(message: impl Into<String>) -> QdrantError {
    QdrantError::Encode(message.into())
}

fn search_limit_from_ast(cmd: &Qail) -> QdrantResult<u64> {
    let mut limit = None;
    for cage in &cmd.cages {
        if let qail_core::ast::CageKind::Limit(n) = cage.kind {
            if n == 0 {
                return Err(QdrantError::Encode(
                    "Qdrant search limit must be positive".to_string(),
                ));
            }
            let parsed = u64::try_from(n)
                .map_err(|_| QdrantError::Encode("Qdrant search limit is too large".to_string()))?;
            if limit.replace(parsed).is_some() {
                return Err(QdrantError::Encode(
                    "Duplicate Qdrant search LIMIT clauses are not supported".to_string(),
                ));
            }
        }
    }
    Ok(limit.unwrap_or(10))
}

fn qdrant_requested_projection_segment<'a>(raw: &'a str, table: &str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed
    } else if let Some(rest) = trimmed
        .strip_prefix(table)
        .and_then(|rest| rest.strip_prefix('.'))
    {
        rest.trim()
    } else {
        trimmed
    }
}

fn qdrant_ast_projection_requests_vector(cmd: &Qail) -> bool {
    use qail_core::ast::Expr;

    cmd.columns.iter().any(|expr| {
        let name = match expr {
            Expr::Named(name) | Expr::Aliased { name, .. } => name,
            _ => return false,
        };
        qdrant_requested_projection_segment(name, &cmd.table)
            .trim_matches('"')
            .eq_ignore_ascii_case("vector")
    })
}

fn qdrant_ast_should_request_vectors(cmd: &Qail) -> bool {
    cmd.with_vector || qdrant_ast_projection_requests_vector(cmd)
}

fn validate_collection_name(collection: &str) -> QdrantResult<()> {
    if collection.trim().is_empty() {
        return Err(encode_error("Qdrant collection name must not be empty"));
    }
    Ok(())
}

fn validate_payload_field_name(field_name: &str) -> QdrantResult<()> {
    if field_name.trim().is_empty() {
        return Err(encode_error("Qdrant payload field name must not be empty"));
    }
    Ok(())
}

fn validate_point_ids_non_empty(ids_len: usize, label: &str) -> QdrantResult<()> {
    if ids_len == 0 {
        return Err(encode_error(format!(
            "Qdrant {label} point id list must not be empty"
        )));
    }
    Ok(())
}

fn validate_point_id(id: &PointId, label: &str) -> QdrantResult<()> {
    match id {
        PointId::Num(_) => Ok(()),
        PointId::Uuid(value) if value.trim().is_empty() => Err(encode_error(format!(
            "Qdrant {label} point id must not be empty"
        ))),
        PointId::Uuid(_) => Ok(()),
    }
}

fn validate_vector_finite(label: &str, vector: &[f32]) -> QdrantResult<()> {
    if vector.is_empty() {
        return Err(encode_error(format!(
            "Qdrant {label} vector must not be empty"
        )));
    }
    if let Some((idx, value)) = vector
        .iter()
        .enumerate()
        .find(|(_, value)| !value.is_finite())
    {
        return Err(encode_error(format!(
            "Qdrant {label} contains non-finite vector value at index {idx}: {value}"
        )));
    }
    Ok(())
}

fn validate_vector_size(vector_size: u64) -> QdrantResult<()> {
    if vector_size == 0 {
        return Err(encode_error(
            "Qdrant collection vector_size must be greater than zero",
        ));
    }
    Ok(())
}

fn validate_score_threshold(score_threshold: Option<f32>) -> QdrantResult<()> {
    if let Some(value) = score_threshold
        && !value.is_finite()
    {
        return Err(encode_error(format!(
            "Qdrant score threshold must be finite, got {value}"
        )));
    }
    Ok(())
}

fn validate_search_limit(limit: u64) -> QdrantResult<()> {
    if limit == 0 {
        return Err(encode_error(
            "Qdrant search limit must be greater than zero",
        ));
    }
    Ok(())
}

fn validate_scroll_limit(limit: u32) -> QdrantResult<()> {
    if limit == 0 {
        return Err(encode_error(
            "Qdrant scroll limit must be greater than zero",
        ));
    }
    Ok(())
}

fn validate_vector_name(vector_name: Option<&str>) -> QdrantResult<()> {
    if let Some(name) = vector_name
        && name.trim().is_empty()
    {
        return Err(encode_error("Qdrant vector name must not be empty"));
    }
    Ok(())
}

fn validate_search_request(request: &encoder::SearchRequest<'_>) -> QdrantResult<()> {
    validate_collection_name(request.collection)?;
    validate_vector_finite("search request", request.vector)?;
    validate_search_limit(request.limit)?;
    validate_score_threshold(request.score_threshold)?;
    validate_vector_name(request.vector_name)
}

fn validate_ast_value_finite(value: &qail_core::ast::Value, label: &str) -> QdrantResult<()> {
    use qail_core::ast::Value;

    match value {
        Value::Float(value) if !value.is_finite() => Err(encode_error(format!(
            "Qdrant {label} contains non-finite float: {value}"
        ))),
        Value::Array(items) => {
            for item in items {
                validate_ast_value_finite(item, label)?;
            }
            Ok(())
        }
        Value::Vector(values) => {
            validate_vector_finite(label, values)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_conditions_finite(
    conditions: &[qail_core::ast::Condition],
    label: &str,
) -> QdrantResult<()> {
    for condition in conditions {
        validate_ast_value_finite(&condition.value, label)?;
    }
    Ok(())
}

fn validate_condition_groups_finite(
    groups: &[Vec<qail_core::ast::Condition>],
    label: &str,
) -> QdrantResult<()> {
    for group in groups {
        validate_conditions_finite(group, label)?;
    }
    Ok(())
}

fn validate_payload_value_finite(
    value: &crate::point::PayloadValue,
    label: &str,
