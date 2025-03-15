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
