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
