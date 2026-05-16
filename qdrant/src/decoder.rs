//! Zero-copy Protobuf decoder for Qdrant gRPC responses.
//!
//! Decodes protobuf wire format directly without intermediate allocations.
//! Matches the zero-copy pattern of proto_encoder.rs.
//!
//! ## Supported Responses
//! - SearchResponse → `Vec<ScoredPoint>`
//! - GetResponse → `Vec<RetrievedPoint>` (same as ScoredPoint with score=0)
//! - ScrollResponse → `ScrollResult { points, next_offset }`

use crate::error::{QdrantError, QdrantResult};
use crate::point::{Payload, PayloadValue, PointId, ScoredPoint};

// ============================================================================
// Wire Type Constants
// ============================================================================

const WIRE_VARINT: u8 = 0;
const WIRE_FIXED64: u8 = 1;
const WIRE_LEN: u8 = 2;
const WIRE_FIXED32: u8 = 5;

/// Maximum recursion depth for nested protobuf Value decoding.
/// Prevents stack overflow from crafted deeply nested Struct/List payloads.
const MAX_DECODE_DEPTH: usize = 32;
/// Maximum protobuf field number allowed by the wire format.
const MAX_PROTO_FIELD_NUMBER: u64 = 536_870_911;

fn ensure_non_empty_decoded_name(value: &str, label: &str) -> QdrantResult<()> {
    if value.trim().is_empty() {
        return Err(QdrantError::Decode(format!("{label} must not be empty")));
    }
    Ok(())
}

fn duplicate_decode_error(label: &str) -> QdrantError {
    QdrantError::Decode(format!("Duplicate {label} fields in Qdrant response"))
}

fn set_decoded_point_id(
    slot: &mut Option<PointId>,
    next: PointId,
    label: &str,
) -> QdrantResult<()> {
    if slot.is_some() {
        return Err(duplicate_decode_error(label));
    }
    *slot = Some(next);
    Ok(())
}

fn set_decoded_score(slot: &mut Option<f32>, next: f32, label: &str) -> QdrantResult<()> {
    if slot.is_some() {
        return Err(duplicate_decode_error(label));
    }
    *slot = Some(next);
    Ok(())
}

fn set_decoded_string(slot: &mut Option<String>, next: String, label: &str) -> QdrantResult<()> {
    if slot.is_some() {
        return Err(duplicate_decode_error(label));
    }
    *slot = Some(next);
    Ok(())
}

// ============================================================================
// SearchResponse Field Numbers
// ============================================================================

const SEARCH_RESULT: u32 = 1;

// ============================================================================
// ScoredPoint Field Numbers
// ============================================================================

const SCORED_POINT_ID: u32 = 1;
const SCORED_POINT_PAYLOAD: u32 = 2;
const SCORED_POINT_SCORE: u32 = 3;
const SCORED_POINT_VECTORS: u32 = 6;

// ============================================================================
// PointId Field Numbers
// ============================================================================

const POINT_ID_NUM: u32 = 1;
const POINT_ID_UUID: u32 = 2;

// ============================================================================
// GetResponse / ScrollResponse Field Numbers
// ============================================================================

/// GetResponse.result (field 1, repeated RetrievedPoint)
const GET_RESULT: u32 = 1;

/// ScrollResponse.next_page_offset (field 1, PointId)
const SCROLL_NEXT_OFFSET: u32 = 1;
/// ScrollResponse.result (field 2, repeated RetrievedPoint)
const SCROLL_RESULT: u32 = 2;

/// RetrievedPoint field numbers (same structure as ScoredPoint but no score)
const RETRIEVED_POINT_ID: u32 = 1;
const RETRIEVED_POINT_PAYLOAD: u32 = 2;
const RETRIEVED_POINT_VECTORS: u32 = 4;

// ============================================================================
// Value message field numbers (for payload decoding)
// ============================================================================

const VALUE_NULL: u32 = 1;
const VALUE_DOUBLE: u32 = 2;
const VALUE_INTEGER: u32 = 3;
const VALUE_STRING: u32 = 4;
const VALUE_BOOL: u32 = 5;
const VALUE_STRUCT: u32 = 6;
const VALUE_LIST: u32 = 7;

// ============================================================================
// Vector output field numbers
// ============================================================================

const VECTORS_OUTPUT_VECTOR: u32 = 1;
const VECTORS_OUTPUT_NAMED: u32 = 2;
const NAMED_VECTORS_OUTPUT_ENTRY: u32 = 1;
const NAMED_VECTOR_ENTRY_KEY: u32 = 1;
const NAMED_VECTOR_ENTRY_VALUE: u32 = 2;
const VECTOR_OUTPUT_DEPRECATED_DATA: u32 = 1;
const VECTOR_OUTPUT_DENSE: u32 = 101;
const DENSE_VECTOR_DATA: u32 = 1;

// ============================================================================
// Varint Decoding
// ============================================================================

/// Decode a varint from the buffer, advancing the cursor.
#[inline]
fn decode_varint(buf: &mut &[u8]) -> QdrantResult<u64> {
    let mut result: u64 = 0;

    for byte_index in 0..10 {
        if buf.is_empty() {
            return Err(QdrantError::Decode(
                "Unexpected end of data in varint".to_string(),
            ));
        }

        let byte = buf[0];
        *buf = &buf[1..];
        let payload = (byte & 0x7F) as u64;

        if byte_index == 9 && payload > 1 {
            return Err(QdrantError::Decode("Varint overflows u64".to_string()));
        }

        result |= payload << (byte_index * 7);

        if byte & 0x80 == 0 {
            return Ok(result);
        }
    }

    Err(QdrantError::Decode("Varint too long".to_string()))
}
