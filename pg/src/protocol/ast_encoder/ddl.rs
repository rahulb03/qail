//! DDL (Data Definition Language) encoders.
//!
//! CREATE TABLE, CREATE INDEX, DROP, ALTER statements.

use bytes::BytesMut;
use qail_core::ast::{
    Action, ColumnGeneration, Constraint, Expr, Qail, TableConstraint, TriggerEvent, TriggerTiming,
};
use qail_core::migrate::policy::{PolicyPermissiveness, PolicyTarget};
use qail_core::transpiler::{escape_identifier, escape_sql_string_literal};

/// Quote a SQL identifier for savepoint names.
fn quote_savepoint_name(name: &str) -> String {
    let clean = name.replace('\0', "").replace('"', "\"\"");
    format!("\"{}\"", clean)
}

/// Map QAIL types to PostgreSQL types.
#[inline]
pub fn map_type(t: &str) -> &str {
    match t {
        "str" | "text" | "string" | "TEXT" => "TEXT",
        "smallint" | "SMALLINT" | "int2" | "INT2" => "SMALLINT",
        "int" | "i32" | "INT" | "INTEGER" => "INT",
        "bigint" | "i64" | "BIGINT" => "BIGINT",
        "uuid" | "UUID" => "UUID",
        "bool" | "boolean" | "BOOLEAN" => "BOOLEAN",
        "dec" | "decimal" | "DECIMAL" => "DECIMAL",
        "float" | "f64" | "DOUBLE PRECISION" => "DOUBLE PRECISION",
        "serial" | "SERIAL" => "SERIAL",
        "bigserial" | "BIGSERIAL" => "BIGSERIAL",
        "timestamp" | "time" | "TIMESTAMP" => "TIMESTAMP",
        "timestamptz" | "TIMESTAMPTZ" => "TIMESTAMPTZ",
        "date" | "DATE" => "DATE",
        // Uppercase JSON / VARCHAR are exact schema types (`ColumnType::to_pg_type`)
        // and pass through like in the SQL preview; only DSL shorthands map.
        "json" | "jsonb" | "JSONB" => "JSONB",
        "varchar" => "VARCHAR(255)",
        _ => t,
    }
}

fn data_type_to_sql(t: &str) -> String {
    let mapped = map_type(t);
    if mapped != t {
        mapped.to_string()
    } else {
        sql_type_fragment_to_sql(t, "TEXT")
    }
}

fn push_joined_ident_list(buf: &mut BytesMut, cols: &[String]) {
    for (i, col) in cols.iter().enumerate() {
        if i > 0 {
            buf.extend_from_slice(b", ");
        }
        push_identifier(buf, col);
    }
}

fn push_identifier(buf: &mut BytesMut, ident: &str) {
    buf.extend_from_slice(escape_identifier(ident).as_bytes());
}

/// FK column list; with `period` the last column is written `PERIOD col`.
fn push_fk_column_list(
    buf: &mut BytesMut,
    cols: &[String],
    period: bool,
) -> Result<(), crate::protocol::EncodeError> {
    if !period {
        push_joined_ident_list(buf, cols);
        return Ok(());
    }
    let Some((last, leading)) = cols.split_last() else {
        return Err(crate::protocol::EncodeError::InvalidAst(
            "PERIOD foreign key needs a period column".to_string(),
        ));
    };
    for col in leading {
        push_identifier(buf, col);
        buf.extend_from_slice(b", ");
    }
    buf.extend_from_slice(b"PERIOD ");
    push_identifier(buf, last);
    Ok(())
}

fn quote_double_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\0', "").replace('"', "\"\""))
}

fn strip_option_quotes(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        if (bytes[0] == b'\'' && bytes[trimmed.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[trimmed.len() - 1] == b'"')
        {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

fn extension_option_to_sql(opt: &str) -> Option<String> {
    let trimmed = opt.trim();
    let (keyword, rest) = trimmed.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }

    match keyword.to_ascii_uppercase().as_str() {
        "SCHEMA" => Some(format!(
            "SCHEMA {}",
            escape_identifier(strip_option_quotes(rest))
        )),
        "VERSION" => Some(format!(
            "VERSION '{}'",
            escape_sql_string_literal(strip_option_quotes(rest))
        )),
        _ => None,
    }
}

fn parse_sequence_i64(value: &str) -> Option<i64> {
    value.trim().parse::<i64>().ok()
}

fn sequence_type_to_sql(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "smallint" | "int2" => Some("SMALLINT"),
        "integer" | "int" | "int4" => Some("INTEGER"),
        "bigint" | "int8" => Some("BIGINT"),
        _ => None,
    }
}

fn sequence_owned_by_to_sql(parts: &[&str]) -> Option<String> {
    if parts.len() == 1 && parts[0].eq_ignore_ascii_case("none") {
        return Some("OWNED BY NONE".to_string());
    }

    let dotted_parts;
    let ident_parts = if parts.len() == 1 {
        dotted_parts = parts[0].split('.').collect::<Vec<_>>();
        dotted_parts.as_slice()
    } else {
        parts
    };
    if !(2..=3).contains(&ident_parts.len()) {
        return None;
    }

    Some(format!(
        "OWNED BY {}",
        ident_parts
            .iter()
            .map(|part| escape_identifier(part))
            .collect::<Vec<_>>()
            .join(".")
    ))
}

fn sequence_option_to_sql(opt: &str) -> Option<String> {
    let parts: Vec<&str> = opt.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }

    match parts[0].to_ascii_lowercase().as_str() {
        "as" if parts.len() == 2 => sequence_type_to_sql(parts[1]).map(|t| format!("AS {t}")),
        "start" => {
            let value = match parts.as_slice() {
                [_, value] => *value,
                [_, with, value] if with.eq_ignore_ascii_case("with") => *value,
                _ => return None,
            };
            parse_sequence_i64(value).map(|n| format!("START WITH {n}"))
        }
        "increment" => {
            let value = match parts.as_slice() {
                [_, value] => *value,
                [_, by, value] if by.eq_ignore_ascii_case("by") => *value,
                _ => return None,
            };
            parse_sequence_i64(value).map(|n| format!("INCREMENT BY {n}"))
        }
        "minvalue" if parts.len() == 2 => {
            parse_sequence_i64(parts[1]).map(|n| format!("MINVALUE {n}"))
        }
        "maxvalue" if parts.len() == 2 => {
            parse_sequence_i64(parts[1]).map(|n| format!("MAXVALUE {n}"))
        }
        "cache" if parts.len() == 2 => parse_sequence_i64(parts[1]).map(|n| format!("CACHE {n}")),
        "cycle" if parts.len() == 1 => Some("CYCLE".to_string()),
        "owned_by" => sequence_owned_by_to_sql(&parts[1..]),
        "owned" if parts.len() >= 3 && parts[1].eq_ignore_ascii_case("by") => {
            sequence_owned_by_to_sql(&parts[2..])
        }
        "no" if parts.len() == 2 && parts[1].eq_ignore_ascii_case("minvalue") => {
            Some("NO MINVALUE".to_string())
        }
        "no" if parts.len() == 2 && parts[1].eq_ignore_ascii_case("maxvalue") => {
            Some("NO MAXVALUE".to_string())
        }
        "no" if parts.len() == 2 && parts[1].eq_ignore_ascii_case("cycle") => {
            Some("NO CYCLE".to_string())
        }
        _ => None,
    }
}

fn push_index_column(buf: &mut BytesMut, column: &str) -> Result<(), crate::protocol::EncodeError> {
    let column = column.trim();
    if column.is_empty() || column.contains('\0') {
        return Err(crate::protocol::EncodeError::InvalidAst(format!(
            "invalid index column: {column:?}"
        )));
    }
    if is_simple_identifier(column) || contains_unquoted_statement_delimiter(column) {
        push_identifier(buf, column);
    } else {
        buf.extend_from_slice(column.as_bytes());
    }
    Ok(())
}

fn push_index_include_column(
    buf: &mut BytesMut,
