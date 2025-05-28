use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json},
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::handler::row_to_json;
use crate::middleware::ApiError;
use crate::rest::branch::validate_branch_name;
use crate::rest::filters::json_into_qail_value;

const BRANCH_MERGE_SAVEPOINT: &str = "qail_branch_merge";

fn identifier_leaf(identifier: &str) -> &str {
    identifier.rsplit('.').next().unwrap_or(identifier)
}

fn identifier_matches_column(identifier: &str, column: &str) -> bool {
    identifier_leaf(identifier).eq_ignore_ascii_case(identifier_leaf(column))
}

fn apply_insert_conflict_target(
    cmd: qail_core::ast::Qail,
    obj: &serde_json::Map<String, Value>,
    pk_col: Option<&str>,
) -> qail_core::ast::Qail {
    match pk_col {
        Some(pk_col) => {
            let updates: Vec<(&str, qail_core::ast::Expr)> = obj
                .keys()
                .filter(|k| !identifier_matches_column(k, pk_col))
                .map(|k| {
                    (
                        k.as_str(),
                        qail_core::ast::Expr::Named(format!("EXCLUDED.{}", k)),
                    )
                })
                .collect();
            if updates.is_empty() {
                cmd.on_conflict_nothing(&[pk_col])
            } else {
                cmd.on_conflict_update(&[pk_col], &updates)
            }
        }
        None => cmd,
    }
}

fn validate_overlay_object_keys(
    operation: &str,
    obj: &serde_json::Map<String, Value>,
) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for key in obj.keys() {
        if !crate::rest::filters::is_safe_identifier(key) {
            return Err(format!(
                "Invalid {} overlay row_data key '{}'",
                operation, key
            ));
        }
        if key.contains('.') {
            return Err(format!(
                "Qualified {} overlay row_data key '{}' is not allowed",
                operation, key
            ));
        }
        let normalized = key.to_ascii_lowercase();
        if !seen.insert(normalized.clone()) {
            return Err(format!(
                "Duplicate {} overlay row_data key '{}'",
                operation, normalized
            ));
        }
    }
    Ok(())
}

fn parse_overlay_object(
    operation: &str,
    row_data_str: &str,
) -> Result<serde_json::Map<String, Value>, String> {
    let val = serde_json::from_str::<Value>(row_data_str)
        .map_err(|e| format!("Invalid {} overlay JSON: {}", operation, e))?;
    match val {
        Value::Object(obj) => Ok(obj),
        _ => Err(format!(
            "Invalid {} overlay row_data: expected object",
            operation
        )),
    }
}

fn ensure_insert_row_pk_matches(
    table: &str,
    row_pk: &str,
    obj: &serde_json::Map<String, Value>,
    pk_col: Option<&str>,
) -> Result<(), String> {
    let Some(pk_col) = pk_col else {
        return Ok(());
    };
    let pk_value = object_value_for_column(obj, pk_col).ok_or_else(|| {
        format!(
            "{}.{}: insert overlay row_data is missing primary key '{}'",
            table, row_pk, pk_col
        )
    })?;
    let pk_text = json_pk_value_to_text(pk_value).ok_or_else(|| {
        format!(
            "{}.{}: insert overlay primary key '{}' must be a scalar",
            table, row_pk, pk_col
        )
    })?;
    if pk_text != row_pk {
        return Err(format!(
            "{}.{}: insert overlay primary key '{}' does not match row_data value '{}'",
            table, row_pk, pk_col, pk_text
        ));
    }
    Ok(())
}

fn ensure_update_row_pk_matches(
    table: &str,
    row_pk: &str,
    obj: &serde_json::Map<String, Value>,
    pk_col: &str,
) -> Result<(), String> {
    let Some(pk_value) = object_value_for_column(obj, pk_col) else {
        return Ok(());
    };
    let pk_text = json_pk_value_to_text(pk_value).ok_or_else(|| {
        format!(
            "{}.{}: update overlay primary key '{}' must be a scalar",
            table, row_pk, pk_col
        )
    })?;
    if pk_text != row_pk {
        return Err(format!(
            "{}.{}: update overlay primary key '{}' does not match row_data value '{}'",
            table, row_pk, pk_col, pk_text
        ));
    }
    Ok(())
}

fn object_value_for_column<'a>(
    obj: &'a serde_json::Map<String, Value>,
    column: &str,
) -> Option<&'a Value> {
    obj.iter()
        .find(|(key, _)| identifier_matches_column(key, column))
        .map(|(_, value)| value)
}

fn json_pk_value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

fn build_branch_overlay_merge_cmd(
    table: &str,
    row_pk: &str,
    operation: &str,
    row_data_str: &str,
    pk_col: Option<&str>,
) -> Result<qail_core::ast::Qail, String> {
    match operation {
        "insert" => {
            let obj = parse_overlay_object(operation, row_data_str)?;
            validate_overlay_object_keys(operation, &obj)?;
            ensure_insert_row_pk_matches(table, row_pk, &obj, pk_col)?;
            let mut q = qail_core::ast::Qail::add(table);
            q = apply_insert_conflict_target(q, &obj, pk_col);
            for (k, v) in obj {
                q = q.set_value(k, json_into_qail_value(v));
            }
            Ok(q)
        }
        "update" => {
            let obj = parse_overlay_object(operation, row_data_str)?;
            validate_overlay_object_keys(operation, &obj)?;
            let pk_col = pk_col.unwrap_or("id");
            ensure_update_row_pk_matches(table, row_pk, &obj, pk_col)?;
            let mut q = qail_core::ast::Qail::set(table);
            for (k, v) in obj {
                q = q.set_value(k, json_into_qail_value(v));
            }
            Ok(q.eq(pk_col, row_pk.to_string()).returning([pk_col]))
        }
        "delete" => {
            let pk_col = pk_col.unwrap_or("id");
            Ok(qail_core::ast::Qail::del(table)
                .eq(pk_col, row_pk.to_string())
                .returning([pk_col]))
        }
        _ => Err(format!(
            "Unsupported branch overlay operation '{}'",
            operation
        )),
    }
}

fn branch_merge_requires_affected_row(operation: &str) -> bool {
    matches!(operation, "update" | "delete")
}

#[derive(Debug, Clone)]
struct BranchOverlayMergeRow {
    table: String,
    row_pk: String,
    operation: String,
    row_data: String,
}

fn required_overlay_merge_string(
    row: &qail_pg::PgRow,
    name: &str,
    idx: usize,
) -> Result<String, String> {
    let value = row
        .try_get_by_name::<String>(name)
        .ok()
        .or_else(|| row.get_string(idx))
        .ok_or_else(|| format!("Invalid branch overlay {} metadata", name))?;
    if value.is_empty() {
        return Err(format!("Invalid empty branch overlay {} metadata", name));
