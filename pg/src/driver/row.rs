//! PostgreSQL Row Helpers
//!
//! Provides convenient methods to extract typed values from row data.
//! Supports both text and binary result formats when column metadata is available.

use super::{PgBytesRow, PgRow};
use crate::types::{FromPg, TypeError};
use bytes::Bytes;

#[inline]
fn column_type_meta(
    column_info: &Option<std::sync::Arc<super::ColumnInfo>>,
    idx: usize,
) -> Result<(u32, i16), TypeError> {
    let info = column_info.as_ref().ok_or_else(|| {
        TypeError::InvalidData(
            "Column metadata unavailable; use query APIs that preserve RowDescription".to_string(),
        )
    })?;

    let oid = info
        .oids
        .get(idx)
        .copied()
        .ok_or_else(|| TypeError::InvalidData(format!("Missing OID for column {}", idx)))?;
    let format =
        info.formats.get(idx).copied().ok_or_else(|| {
            TypeError::InvalidData(format!("Missing format code for column {}", idx))
        })?;
    Ok((oid, format))
}

#[inline]
fn parse_bool_text(bytes: &[u8]) -> Option<bool> {
    match std::str::from_utf8(bytes).ok()?.trim() {
        "t" | "T" | "true" | "TRUE" | "1" => Some(true),
        "f" | "F" | "false" | "FALSE" | "0" => Some(false),
        _ => None,
    }
}

/// Trait for types that can be constructed from a database row.
///
/// Implement this trait on your structs to enable typed fetching:
/// ```ignore
/// impl QailRow for User {
///     fn columns() -> &'static [&'static str] {
///         &["id", "name", "email"]
///     }
///     
///     fn from_row(row: &PgRow) -> Self {
///         User {
///             // Metadata-aware decoders (OID + text/binary format).
///             id: row
///                 .try_get_by_name::<qail_pg::Uuid>("id")
///                 .map(|v| v.0)
///                 .unwrap_or_default(),
///             name: row.try_get_by_name::<String>("name").unwrap_or_default(),
///             email: row.try_get_by_name::<String>("email").unwrap_or_default(),
///         }
///     }
/// }
///
/// // Then use:
/// let users: Vec<User> = driver.fetch_typed::<User>(&query).await?;
/// ```
pub trait QailRow: Sized {
    /// Return the column names this struct expects.
    /// These are used to automatically build SELECT queries.
    fn columns() -> &'static [&'static str];

    /// Construct an instance from a PgRow.
    /// Column indices match the order returned by `columns()`.
    fn from_row(row: &PgRow) -> Self;
}

impl PgRow {
    /// Decode a non-null column into any `FromPg` type using backend OID/format metadata.
    ///
    /// Returns:
    /// - `TypeError::UnexpectedNull` if the column value is NULL
    /// - `TypeError::InvalidData` if the column index is out of bounds or metadata is missing
    /// - other `TypeError` variants from the target decoder
    pub fn try_get<T: FromPg>(&self, idx: usize) -> Result<T, TypeError> {
        let cell = self
            .columns
            .get(idx)
            .ok_or_else(|| TypeError::InvalidData(format!("Column index {} out of bounds", idx)))?;

        let bytes = cell.as_deref().ok_or(TypeError::UnexpectedNull)?;
        let (oid, format) = self.column_type_meta(idx)?;
        T::from_pg(bytes, oid, format)
    }

    /// Decode a possibly-null column into `Option<T>` using backend OID/format metadata.
    ///
    /// Returns `Ok(None)` when the column is SQL NULL.
    pub fn try_get_opt<T: FromPg>(&self, idx: usize) -> Result<Option<T>, TypeError> {
        let cell = self
            .columns
            .get(idx)
            .ok_or_else(|| TypeError::InvalidData(format!("Column index {} out of bounds", idx)))?;

        match cell {
            None => Ok(None),
            Some(bytes) => {
                let (oid, format) = self.column_type_meta(idx)?;
                Ok(Some(T::from_pg(bytes, oid, format)?))
            }
        }
    }

    /// Decode a non-null column by name into any `FromPg` type.
    pub fn try_get_by_name<T: FromPg>(&self, name: &str) -> Result<T, TypeError> {
        let idx = self
            .column_index(name)
            .ok_or_else(|| TypeError::InvalidData(format!("Unknown column name '{}'", name)))?;
        self.try_get(idx)
    }

    /// Decode a possibly-null column by name into `Option<T>`.
    pub fn try_get_opt_by_name<T: FromPg>(&self, name: &str) -> Result<Option<T>, TypeError> {
        let idx = self
            .column_index(name)
            .ok_or_else(|| TypeError::InvalidData(format!("Unknown column name '{}'", name)))?;
        self.try_get_opt(idx)
    }

    fn column_type_meta(&self, idx: usize) -> Result<(u32, i16), TypeError> {
        column_type_meta(&self.column_info, idx)
    }

    /// Get a column value as String.
    /// Returns None if the value is NULL or invalid UTF-8.
    pub fn get_string(&self, idx: usize) -> Option<String> {
        self.columns
            .get(idx)?
            .as_ref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok().map(str::to_owned))
    }

    /// Get a column value as i32.
    pub fn get_i32(&self, idx: usize) -> Option<i32> {
        if self.column_info.is_some()
            && let Ok(v) = self.try_get::<i32>(idx)
        {
            return Some(v);
        }
        let bytes = self.columns.get(idx)?.as_ref()?;
        std::str::from_utf8(bytes).ok()?.parse().ok()
    }

    /// Get a column value as i64.
    pub fn get_i64(&self, idx: usize) -> Option<i64> {
        if self.column_info.is_some()
            && let Ok(v) = self.try_get::<i64>(idx)
        {
            return Some(v);
        }
        let bytes = self.columns.get(idx)?.as_ref()?;
        std::str::from_utf8(bytes).ok()?.parse().ok()
    }

    /// Get a column value as f64.
    pub fn get_f64(&self, idx: usize) -> Option<f64> {
        if self.column_info.is_some()
            && let Ok(v) = self.try_get::<f64>(idx)
        {
            return Some(v);
        }
        let bytes = self.columns.get(idx)?.as_ref()?;
        std::str::from_utf8(bytes).ok()?.parse().ok()
    }

    /// Get a column value as bool.
    pub fn get_bool(&self, idx: usize) -> Option<bool> {
        if self.column_info.is_some()
            && let Ok(v) = self.try_get::<bool>(idx)
        {
            return Some(v);
        }
        let bytes = self.columns.get(idx)?.as_ref()?;
        parse_bool_text(bytes)
    }

    /// Check if a column is NULL.
    pub fn is_null(&self, idx: usize) -> bool {
        self.columns.get(idx).map(|v| v.is_none()).unwrap_or(true)
    }

    /// Get raw bytes of a column.
    pub fn get_bytes(&self, idx: usize) -> Option<&[u8]> {
        self.columns.get(idx)?.as_ref().map(|v| v.as_slice())
    }

    /// Get number of columns in the row.
    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// Check if the row has no columns.
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Get a column value as UUID string.
    /// Handles both text format (36-char string) and binary format (16 bytes).
    pub fn get_uuid(&self, idx: usize) -> Option<String> {
        let bytes = self.columns.get(idx)?.as_ref()?;

        if bytes.len() == 16 {
            // Binary format - decode 16 bytes
            use crate::protocol::types::decode_uuid;
            decode_uuid(bytes).ok()
        } else {
            // Text format - return as-is
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
    }

    /// Get a column value as JSON string.
