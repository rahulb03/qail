//! PostgreSQL array decoding that keeps dimensions, lower bounds and NULL
//! elements, in both text and binary result formats.

use super::{FromPg, TypeError};
use crate::protocol::types::{array_element_oid, oid};

/// PostgreSQL `MAXDIM`.
const MAX_DIMENSIONS: usize = 6;

/// `box[]` is the only built-in array whose text form separates elements with `;`.
const BOX_ARRAY_OID: u32 = 1020;

/// One array dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArrayDimension {
    /// Number of elements along this dimension.
    pub len: usize,
    /// Subscript of the first element (1 unless the array was built otherwise).
    pub lower_bound: i32,
}

/// A PostgreSQL array of any shape.
///
/// Elements are stored in row-major order (the last subscript varies
/// fastest), as PostgreSQL sends them. SQL NULL elements are `None`.
/// An empty array has no dimensions.
#[derive(Debug, Clone, PartialEq)]
pub struct PgArray<T> {
    dimensions: Vec<ArrayDimension>,
    elements: Vec<Option<T>>,
}

impl<T> PgArray<T> {
    /// Dimensions, outermost first.
    pub fn dimensions(&self) -> &[ArrayDimension] {
        &self.dimensions
    }

    /// Number of dimensions (0 for an empty array).
    pub fn ndim(&self) -> usize {
        self.dimensions.len()
    }

    /// Elements in row-major order; `None` is SQL NULL.
    pub fn elements(&self) -> &[Option<T>] {
        &self.elements
    }

    /// Consume the array, returning its elements in row-major order.
    pub fn into_elements(self) -> Vec<Option<T>> {
        self.elements
    }

    /// Whether the array has no elements.
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }
}

impl<T: FromPg> FromPg for PgArray<T> {
    /// Binary elements decode with the element OID from the array header.
    /// Text elements decode with the element OID of a built-in array OID, or
    /// OID 0 for other arrays; decoders that check the OID then refuse them.
    fn from_pg(bytes: &[u8], oid_val: u32, format: i16) -> Result<Self, TypeError> {
        match format {
            1 => {
                let raw = parse_binary_array(bytes)?;
                let elements = decode_elements(raw.elements, raw.element_oid, 1)?;
                Ok(PgArray {
                    dimensions: raw.dimensions,
                    elements,
                })
            }
            0 => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|e| TypeError::InvalidData(format!("Invalid UTF-8: {}", e)))?;
                let delimiter = if oid_val == BOX_ARRAY_OID { ';' } else { ',' };
                let (dimensions, raw) = parse_text_array(text, delimiter)?;
                let element_oid = array_element_oid(oid_val).unwrap_or(0);
                let elements = raw
                    .iter()
                    .map(|element| element.as_deref().map(str::as_bytes))
                    .collect();
                let elements = decode_elements(elements, element_oid, 0)?;
                Ok(PgArray {
                    dimensions,
                    elements,
                })
            }
            other => Err(TypeError::InvalidData(format!(
                "Unsupported array format code: {}",
                other
            ))),
        }
    }
}

fn decode_elements<T: FromPg>(
    raw: Vec<Option<&[u8]>>,
    element_oid: u32,
    format: i16,
) -> Result<Vec<Option<T>>, TypeError> {
    raw.into_iter()
        .enumerate()
        .map(|(idx, element)| {
            element
                .map(|bytes| T::from_pg(bytes, element_oid, format))
                .transpose()
                .map_err(|e| TypeError::InvalidData(format!("array element {}: {}", idx, e)))
        })
