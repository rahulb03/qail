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
    use qail_pg::protocol::types::oid as pg_oid;
    use qail_pg::{Cidr, Date, FromPg, Inet, Json, MacAddr, Numeric, Time, Timestamp, Uuid};

    if format == 0 {
        // Text format.
        return match std::str::from_utf8(bytes) {
            Ok(s) => text_to_json_typed(s, oid),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        };
    }

    // Binary format.
    match oid {
        pg_oid::BOOL => match bool::from_pg(bytes, oid, format) {
            Ok(b) => serde_json::Value::Bool(b),
            Err(_) => serde_json::Value::Null,
        },
        pg_oid::INT2 | pg_oid::INT4 => match i32::from_pg(bytes, oid, format) {
            Ok(n) => serde_json::Value::Number(n.into()),
            Err(_) => serde_json::Value::Null,
        },
        pg_oid::INT8 | pg_oid::OID => match i64::from_pg(bytes, oid, format) {
            Ok(n) => serde_json::Value::Number(n.into()),
            Err(_) => serde_json::Value::Null,
        },
        pg_oid::FLOAT4 | pg_oid::FLOAT8 => match f64::from_pg(bytes, oid, format) {
            Ok(f) => match serde_json::Number::from_f64(f) {
                Some(num) => serde_json::Value::Number(num),
                None => serde_json::Value::Null,
            },
            Err(_) => serde_json::Value::Null,
        },
        pg_oid::NUMERIC => match Numeric::from_pg(bytes, oid, format) {
            Ok(n) => numeric_to_json(n.as_str()),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::JSON | pg_oid::JSONB => match Json::from_pg(bytes, oid, format) {
            Ok(j) => match serde_json::from_str(&j.0) {
                Ok(v) => v,
                Err(_) => serde_json::Value::String(j.0),
            },
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::UUID => match Uuid::from_pg(bytes, oid, format) {
            Ok(u) => serde_json::Value::String(u.0),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::INET => match Inet::from_pg(bytes, oid, format) {
            Ok(v) => serde_json::Value::String(v.0),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::CIDR => match Cidr::from_pg(bytes, oid, format) {
            Ok(v) => serde_json::Value::String(v.0),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::MACADDR => match MacAddr::from_pg(bytes, oid, format) {
            Ok(v) => serde_json::Value::String(v.0),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        // Infinity keeps the text-format spelling; a saturated epoch number
        // would read as a real instant.
        pg_oid::TIMESTAMP | pg_oid::TIMESTAMPTZ => match Timestamp::from_pg(bytes, oid, format) {
            Ok(ts) if ts.is_infinity() => serde_json::Value::String("infinity".to_string()),
            Ok(ts) if ts.is_neg_infinity() => serde_json::Value::String("-infinity".to_string()),
            Ok(ts) => serde_json::Value::Number(ts.to_unix_secs().into()),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::DATE => match Date::from_pg(bytes, oid, format) {
            Ok(d) if d.is_infinity() => serde_json::Value::String("infinity".to_string()),
            Ok(d) if d.is_neg_infinity() => serde_json::Value::String("-infinity".to_string()),
            Ok(d) => serde_json::Value::Number(d.days.into()),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        pg_oid::TIME => match Time::from_pg(bytes, oid, format) {
            Ok(t) => serde_json::Value::Number(t.usec.into()),
            Err(_) => serde_json::Value::String(format!("\\x{}", hex_encode(bytes))),
        },
        _ => {
            crate::metrics::record_rpc_binary_decode_fallback();
            serde_json::Value::String(format!("\\x{}", hex_encode(bytes)))
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
