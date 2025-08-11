//! PgRow → JSON conversion utilities.
//!
//! Converts PostgreSQL wire-protocol rows to `serde_json::Value`
//! using OID-directed type mapping when column metadata is available.

/// Convert a PgRow to a JSON object with column names as keys.
///
/// Used by both the QAIL handler and the REST handler.
pub fn row_to_json(row: &qail_pg::PgRow) -> serde_json::Value {
    let column_names: Vec<(String, usize)> = if let Some(ref info) = row.column_info {
        let mut pairs: Vec<_> = info.name_to_index.iter().collect();
        pairs.sort_by_key(|(_, idx)| *idx);
        pairs
            .into_iter()
            .map(|(name, idx)| (name.clone(), *idx))
            .collect()
    } else {
        (0..row.columns.len())
            .map(|i| (format!("col_{}", i), i))
            .collect()
    };

    let mut obj = serde_json::Map::new();

    // Use OID + format conversion when ColumnInfo is available.
    let col_info = row.column_info.as_ref();

    for (col_name, i) in column_names {
        let value = if let Some(bytes) = row.columns.get(i).and_then(|v| v.as_deref()) {
            let oid = match col_info {
                Some(info) => match info.oids.get(i) {
                    Some(o) => *o,
                    None => 0,
                },
                None => 0,
            };
            let format = match col_info {
                Some(info) => match info.formats.get(i) {
                    Some(f) => *f,
                    None => 0,
                },
                None => 0,
            };
            bytes_to_json_typed(bytes, oid, format)
        } else {
            serde_json::Value::Null
        };

        obj.insert(col_name, value);
    }

    serde_json::Value::Object(obj)
}

/// Convert a PgRow to a JSON array (no column names — positional).
pub(crate) fn row_to_array(row: &qail_pg::PgRow) -> Vec<serde_json::Value> {
    row.columns
        .iter()
        .map(|col| match col {
            Some(bytes) => {
                let Ok(s) = std::str::from_utf8(bytes) else {
                    return serde_json::Value::String(format!("\\x{}", hex_encode(bytes)));
                };
                if (s.starts_with('{') && s.ends_with('}'))
                    || (s.starts_with('[') && s.ends_with(']'))
                {
                    match serde_json::from_str(s) {
                        Ok(v) => v,
                        Err(_) => serde_json::Value::String(s.to_string()),
                    }
                } else if let Ok(n) = s.parse::<i64>() {
                    serde_json::Value::Number(n.into())
                } else if let Ok(f) = s.parse::<f64>() {
                    match serde_json::Number::from_f64(f) {
                        Some(num) => serde_json::Value::Number(num),
                        None => serde_json::Value::String(s.to_string()),
                    }
                } else if s == "t" || s == "true" {
                    serde_json::Value::Bool(true)
                } else if s == "f" || s == "false" {
                    serde_json::Value::Bool(false)
                } else {
                    serde_json::Value::String(s.to_string())
                }
            }
            None => serde_json::Value::Null,
        })
        .collect()
}

/// Convert raw PostgreSQL bytes to JSON using OID + format (text/binary).
#[inline]
fn bytes_to_json_typed(bytes: &[u8], oid: u32, format: i16) -> serde_json::Value {
