//! Zero-copy Protobuf encoder for Qdrant gRPC protocol.
//!
//! This module implements direct wire format encoding without intermediate
//! struct allocations. Key optimizations:
//! - Pre-computed field tag bytes
//! - Buffer reuse via BytesMut
//! - Direct memcpy for vectors (no per-element loop)
//!
//! ## Supported Operations
//! - Search (with filters)
//! - Upsert (with payload)
//! - Delete points (numeric + UUID)
//! - Get points by ID
//! - Scroll (paginated iteration)
//! - Create / Delete collection
//! - Update payload
//! - Create field index

use crate::error::{QdrantError, QdrantResult};
use bytes::{BufMut, BytesMut};

// ============================================================================
// SearchPoints Field Tags (pre-computed)
// ============================================================================
// Tag = (field_number << 3) | wire_type

/// Field 1: collection_name (string) -> (1 << 3) | 2 = 0x0A
const SEARCH_COLLECTION: u8 = 0x0A;
/// Field 2: vector (repeated float, packed) -> (2 << 3) | 2 = 0x12
const SEARCH_VECTOR: u8 = 0x12;
/// Field 3: filter (message) -> (3 << 3) | 2 = 0x1A
const SEARCH_FILTER: u8 = 0x1A;
/// Field 4: limit (uint64) -> (4 << 3) | 0 = 0x20
const SEARCH_LIMIT: u8 = 0x20;
/// Field 6: with_payload (message) -> (6 << 3) | 2 = 0x32
const SEARCH_WITH_PAYLOAD: u8 = 0x32;
/// Field 8: score_threshold (float) -> (8 << 3) | 5 = 0x45
const SEARCH_SCORE_THRESHOLD: u8 = 0x45;
/// Field 10: vector_name (string) -> (10 << 3) | 2 = 0x52
const SEARCH_VECTOR_NAME: u8 = 0x52;
/// Field 11: with_vectors (message) -> (11 << 3) | 2 = 0x5A
const SEARCH_WITH_VECTORS: u8 = 0x5A;

// ============================================================================
// ScrollPoints Field Tags
// ============================================================================

/// Field 1: collection_name (string) -> 0x0A
const SCROLL_COLLECTION: u8 = 0x0A;
/// Field 2: filter (message) -> 0x12
const SCROLL_FILTER: u8 = 0x12;
/// Field 3: offset (PointId) -> 0x1A
const SCROLL_OFFSET: u8 = 0x1A;
/// Field 4: limit (uint32) -> 0x20
const SCROLL_LIMIT: u8 = 0x20;
/// Field 6: with_payload selector -> 0x32
const SCROLL_WITH_PAYLOAD: u8 = 0x32;
/// Field 7: with_vectors selector -> 0x3A
const SCROLL_WITH_VECTORS: u8 = 0x3A;

// ============================================================================
// UpsertPoints Field Tags
// ============================================================================

/// Field 1: collection_name (string) -> 0x0A
const UPSERT_COLLECTION: u8 = 0x0A;
/// Field 2: wait (bool) -> (2 << 3) | 0 = 0x10
const UPSERT_WAIT: u8 = 0x10;
/// Field 3: points (repeated PointStruct) -> (3 << 3) | 2 = 0x1A
const UPSERT_POINTS: u8 = 0x1A;

// ============================================================================
// PointStruct Field Tags
// ============================================================================

/// Field 1: id (PointId) -> 0x0A
const POINT_ID: u8 = 0x0A;
/// Field 4: vectors (Vectors) -> (4 << 3) | 2 = 0x22 (field 2 is deprecated)
const POINT_VECTORS: u8 = 0x22;
/// Field 3: payload (map) -> (3 << 3) | 2 = 0x1A
const POINT_PAYLOAD: u8 = 0x1A;

// ============================================================================
// PointId Field Tags
// ============================================================================

/// Field 1: num (uint64) -> (1 << 3) | 0 = 0x08
const POINT_ID_NUM: u8 = 0x08;
/// Field 2: uuid (string) -> (2 << 3) | 2 = 0x12
const POINT_ID_UUID: u8 = 0x12;

// ============================================================================
// Filter Field Tags (qdrant.Filter message)
// ============================================================================

/// Filter.should (field 1, repeated Condition) -> 0x0A
const FILTER_SHOULD: u8 = 0x0A;
/// Filter.must (field 2, repeated Condition) -> 0x12
const FILTER_MUST: u8 = 0x12;
/// Filter.must_not (field 3, repeated Condition) -> 0x1A
const FILTER_MUST_NOT: u8 = 0x1A;
/// Condition.filter (field 4, nested Filter message) -> 0x22
const CONDITION_FILTER: u8 = 0x22;
/// Condition.has_id (field 3, HasIdCondition message) -> 0x1A
const CONDITION_HAS_ID: u8 = 0x1A;
/// Condition.is_null (field 5, IsNullCondition message) -> 0x2A
const CONDITION_IS_NULL: u8 = 0x2A;

// ============================================================================
// Varint Encoding
// ============================================================================

/// Encode a varint (variable-length integer) into the buffer.
/// Uses 7 bits per byte, MSB indicates continuation.
#[inline]
pub fn encode_varint(buf: &mut BytesMut, mut value: usize) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            buf.put_u8(byte);
            break;
        } else {
            buf.put_u8(byte | 0x80);
        }
    }
}

/// Encode a u64 varint.
#[inline]
pub fn encode_varint_u64(buf: &mut BytesMut, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            buf.put_u8(byte);
            break;
        } else {
            buf.put_u8(byte | 0x80);
        }
    }
}

#[inline]
fn extend_f32_le_slice(buf: &mut BytesMut, values: &[f32]) {
    #[cfg(target_endian = "little")]
    {
        // Protobuf fixed32 values are little-endian. On little-endian targets,
        // f32 memory layout already matches the wire format.
        let float_bytes: &[u8] = bytemuck::cast_slice(values);
        buf.extend_from_slice(float_bytes);
    }

    #[cfg(not(target_endian = "little"))]
    {
        for value in values {
            buf.extend_from_slice(&value.to_le_bytes());
        }
    }
}

fn encode_error(message: impl Into<String>) -> QdrantError {
    QdrantError::Encode(message.into())
}

fn ensure_non_empty_name(value: &str, label: &str) -> QdrantResult<()> {
    if value.trim().is_empty() {
        return Err(encode_error(format!("Qdrant {label} must not be empty")));
    }
    Ok(())
}

fn ensure_collection_name(collection: &str) -> QdrantResult<()> {
    ensure_non_empty_name(collection, "collection name")
}

fn ensure_payload_key(key: &str) -> QdrantResult<()> {
    ensure_non_empty_name(key, "payload field name")
}

fn ensure_vector_name(vector_name: Option<&str>) -> QdrantResult<()> {
    if let Some(name) = vector_name {
        ensure_non_empty_name(name, "vector name")?;
    }
    Ok(())
}

fn ensure_vector(label: &str, vector: &[f32]) -> QdrantResult<()> {
    if vector.is_empty() {
        return Err(encode_error(format!("Qdrant {label} must not be empty")));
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

fn ensure_search_limit(limit: u64) -> QdrantResult<()> {
    if limit == 0 {
        return Err(encode_error(
            "Qdrant search limit must be greater than zero",
        ));
    }
    Ok(())
}

fn ensure_scroll_limit(limit: u32) -> QdrantResult<()> {
    if limit == 0 {
        return Err(encode_error(
            "Qdrant scroll limit must be greater than zero",
        ));
    }
    Ok(())
}

fn ensure_score_threshold(score_threshold: Option<f32>) -> QdrantResult<()> {
    if let Some(value) = score_threshold
        && !value.is_finite()
    {
        return Err(encode_error(format!(
            "Qdrant score threshold must be finite, got {value}"
        )));
    }
    Ok(())
}

fn ensure_search_request(request: &SearchRequest<'_>) -> QdrantResult<()> {
    ensure_collection_name(request.collection)?;
    ensure_vector("search vector", request.vector)?;
    ensure_search_limit(request.limit)?;
    ensure_score_threshold(request.score_threshold)?;
    ensure_vector_name(request.vector_name)
}

fn ensure_point_id(id: &crate::PointId, label: &str) -> QdrantResult<()> {
    match id {
        crate::PointId::Num(_) => Ok(()),
        crate::PointId::Uuid(value) => ensure_non_empty_name(value, label),
    }
}

fn ensure_point_ids(ids: &[crate::PointId], label: &str) -> QdrantResult<()> {
    if ids.is_empty() {
        return Err(encode_error(format!(
            "Qdrant {label} point id list must not be empty"
        )));
    }
    for id in ids {
        ensure_point_id(id, label)?;
    }
    Ok(())
}

fn ensure_payload_value(value: &crate::point::PayloadValue, label: &str) -> QdrantResult<()> {
    use crate::point::PayloadValue;

    match value {
        PayloadValue::Float(value) if !value.is_finite() => Err(encode_error(format!(
            "Qdrant {label} contains non-finite payload float: {value}"
        ))),
        PayloadValue::List(items) => {
            for item in items {
                ensure_payload_value(item, label)?;
            }
            Ok(())
        }
        PayloadValue::Object(map) => ensure_payload(map, label),
        _ => Ok(()),
    }
}

fn ensure_payload(payload: &crate::point::Payload, label: &str) -> QdrantResult<()> {
    for (key, value) in payload {
        ensure_payload_key(key)?;
        ensure_payload_value(value, label)?;
    }
    Ok(())
}

fn ensure_points(points: &[crate::Point]) -> QdrantResult<()> {
    if points.is_empty() {
        return Err(encode_error("Qdrant upsert point list must not be empty"));
    }
    for (idx, point) in points.iter().enumerate() {
        ensure_point_id(&point.id, "upsert")?;
        ensure_vector(&format!("upsert point {idx} vector"), &point.vector)?;
        ensure_payload(&point.payload, &format!("upsert point {idx} payload"))?;
    }
    Ok(())
}

fn ensure_f64_finite(value: f64, label: &str) -> QdrantResult<()> {
    if !value.is_finite() {
        return Err(encode_error(format!(
            "Qdrant {label} must be finite, got {value}"
        )));
    }
    Ok(())
}

// ============================================================================
// SearchPoints Encoder
// ============================================================================

/// Common search request fields shared by all search encoders.
#[derive(Clone, Copy)]
pub struct SearchRequest<'a> {
    pub collection: &'a str,
    pub vector: &'a [f32],
    pub limit: u64,
    pub score_threshold: Option<f32>,
    pub vector_name: Option<&'a str>,
    pub with_vectors: bool,
}

/// Encode a SearchPoints request directly to protobuf wire format.
///
/// # Arguments
/// * `buf` - Reusable buffer (cleared before writing)
/// * `collection` - Collection name
/// * `vector` - Query vector (directly memcpy'd)
/// * `limit` - Max results
/// * `score_threshold` - Optional minimum score
/// * `vector_name` - Optional named vector field
///
/// # Zero-Copy Optimization
/// The vector is written via direct memory copy, avoiding per-element encoding.
pub fn encode_search_proto(
    buf: &mut BytesMut,
    collection: &str,
    vector: &[f32],
    limit: u64,
    score_threshold: Option<f32>,
    vector_name: Option<&str>,
    with_vectors: bool,
) -> QdrantResult<()> {
    ensure_search_request(&SearchRequest {
        collection,
        vector,
        limit,
        score_threshold,
        vector_name,
        with_vectors,
    })?;

    buf.clear();

    // Field 1: collection_name (string)
    buf.put_u8(SEARCH_COLLECTION);
    encode_varint(buf, collection.len());
    buf.extend_from_slice(collection.as_bytes());

    // Field 2: vector (packed repeated float)
    // This is the key optimization - direct memcpy of float bytes!
    buf.put_u8(SEARCH_VECTOR);
    let vector_bytes_len = vector.len() * 4; // f32 = 4 bytes
    encode_varint(buf, vector_bytes_len);

    extend_f32_le_slice(buf, vector);

    // Field 4: limit (varint)
    buf.put_u8(SEARCH_LIMIT);
    encode_varint_u64(buf, limit);

    // Field 6: with_payload = true
    encode_with_payload_true(buf);

    // Field 8: score_threshold (float, optional)
    if let Some(threshold) = score_threshold {
        buf.put_u8(SEARCH_SCORE_THRESHOLD);
        buf.put_f32_le(threshold);
    }

    // Field 10: vector_name (string, optional)
    if let Some(name) = vector_name {
        buf.put_u8(SEARCH_VECTOR_NAME);
        encode_varint(buf, name.len());
        buf.extend_from_slice(name.as_bytes());
    }

    // Field 11: with_vectors = true (optional)
    if with_vectors {
        encode_search_with_vectors_selector(buf, vector_name);
    }

    Ok(())
}

/// Encode a SearchPoints request with QAIL AST filter conditions.
///
/// This is the filtered search path — translates QAIL conditions into
/// Qdrant's protobuf Filter message (must/should arrays of Condition).
pub fn encode_search_with_filter_proto(
    buf: &mut BytesMut,
    request: SearchRequest<'_>,
    conditions: &[qail_core::ast::Condition],
    is_or: bool,
) -> QdrantResult<()> {
    let (must_conditions, should_conditions): (
        &[qail_core::ast::Condition],
        &[qail_core::ast::Condition],
    ) = if is_or {
        (&[], conditions)
    } else {
        (conditions, &[])
    };

    encode_search_with_filter_groups_proto(buf, request, must_conditions, should_conditions)
}

/// Encode a SearchPoints request with grouped filter conditions.
///
/// `must_conditions` are combined as AND, `should_conditions` as OR.
pub fn encode_search_with_filter_groups_proto(
    buf: &mut BytesMut,
    request: SearchRequest<'_>,
    must_conditions: &[qail_core::ast::Condition],
    should_conditions: &[qail_core::ast::Condition],
) -> QdrantResult<()> {
    ensure_search_request(&request)?;
    buf.clear();

    // Field 1: collection_name
    buf.put_u8(SEARCH_COLLECTION);
    encode_varint(buf, request.collection.len());
    buf.extend_from_slice(request.collection.as_bytes());

    // Field 2: vector (packed floats, zero-copy)
    buf.put_u8(SEARCH_VECTOR);
    let vector_bytes_len = request.vector.len() * 4;
    encode_varint(buf, vector_bytes_len);
    extend_f32_le_slice(buf, request.vector);

    // Field 3: filter (Filter message)
    if !must_conditions.is_empty() || !should_conditions.is_empty() {
        let filter_buf = encode_filter_message_grouped(must_conditions, should_conditions)?;
        buf.put_u8(SEARCH_FILTER);
        encode_varint(buf, filter_buf.len());
        buf.extend_from_slice(&filter_buf);
    }

    // Field 4: limit
    buf.put_u8(SEARCH_LIMIT);
    encode_varint_u64(buf, request.limit);

    // Field 6: with_payload = true
    encode_with_payload_true(buf);

    // Field 8: score_threshold
    if let Some(threshold) = request.score_threshold {
        buf.put_u8(SEARCH_SCORE_THRESHOLD);
        buf.put_f32_le(threshold);
    }

    // Field 10: vector_name
    if let Some(name) = request.vector_name {
        buf.put_u8(SEARCH_VECTOR_NAME);
        encode_varint(buf, name.len());
        buf.extend_from_slice(name.as_bytes());
    }

    // Field 11: with_vectors = true (optional)
    if request.with_vectors {
        encode_search_with_vectors_selector(buf, request.vector_name);
    }

    Ok(())
}

/// Encode a SearchPoints request where OR conditions are preserved per-cage.
///
/// Every OR cage is encoded as a nested `Filter { should: [...] }` wrapped
/// in the outer filter's `must`, preserving:
/// `(A OR B) AND (C OR D)` instead of flattening to `A OR B OR C OR D`.
pub fn encode_search_with_filter_grouped_cages_proto(
    buf: &mut BytesMut,
    request: SearchRequest<'_>,
    must_conditions: &[qail_core::ast::Condition],
    should_groups: &[Vec<qail_core::ast::Condition>],
) -> QdrantResult<()> {
