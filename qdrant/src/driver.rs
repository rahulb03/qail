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
