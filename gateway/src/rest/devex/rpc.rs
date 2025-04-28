use axum::{extract::State, response::Json};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::middleware::ApiError;
use crate::rest::handlers::{
    minimum_required_rpc_args, normalize_pg_type_name, parse_rpc_input_arg_names,
};

fn is_callable_rpc_ident(segment: &str) -> bool {
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn callable_rpc_allow_list_key(schema_name: &str, function_name: &str) -> Option<String> {
    if !is_callable_rpc_ident(schema_name) || !is_callable_rpc_ident(function_name) {
        return None;
    }
    Some(format!(
        "{}.{}",
        schema_name.to_ascii_lowercase(),
        function_name.to_ascii_lowercase()
    ))
}

fn normalize_contract_arg_types(
    raw_arg_types_json: &str,
    total_args: usize,
) -> Result<Vec<String>, ApiError> {
    let arg_types: Vec<String> = serde_json::from_str(raw_arg_types_json)
        .map_err(|e| ApiError::internal(format!("Invalid RPC arg type metadata: {}", e)))?;
    let arg_types: Vec<String> = arg_types
        .into_iter()
        .map(|t| normalize_pg_type_name(&t))
        .collect();

    if arg_types.len() != total_args {
        return Err(ApiError::internal(format!(
            "Invalid RPC arg type metadata length: expected {}, got {}",
            total_args,
            arg_types.len()
        )));
    }

    Ok(arg_types)
}

fn rpc_contract_allow_list_names(rpc_allow_list: &HashSet<String>) -> Vec<String> {
    let mut names: Vec<String> = rpc_allow_list
        .iter()
        .filter_map(|name| {
            let (schema_name, function_name) = name.split_once('.')?;
            callable_rpc_allow_list_key(schema_name, function_name)
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

fn rpc_contract_catalog_row_limit(allowed_function_count: usize) -> i64 {
    const MIN_CONTRACT_ROWS: usize = 5_000;
    const MAX_CONTRACT_ROWS: usize = 50_000;
    const OVERLOADS_PER_FUNCTION_BUDGET: usize = 16;

    allowed_function_count
        .saturating_mul(OVERLOADS_PER_FUNCTION_BUDGET)
        .clamp(MIN_CONTRACT_ROWS, MAX_CONTRACT_ROWS) as i64
}

struct RpcContractCatalogQuery {
    sql: &'static str,
    params: Vec<Option<Vec<u8>>>,
}

const RPC_CONTRACT_CATALOG_SQL: &str = "\
SELECT \
    n.nspname::text AS schema_name, \
    p.proname::text AS function_name, \
    p.pronargs::int4 AS total_args, \
    p.pronargdefaults::int4 AS default_args, \
    (p.provariadic <> 0) AS is_variadic, \
    COALESCE(to_jsonb(COALESCE(p.proargnames, ARRAY[]::text[])), '[]'::jsonb)::text AS arg_names_json, \
    COALESCE(to_jsonb(COALESCE(p.proargmodes, ARRAY[]::\"char\"[])), '[]'::jsonb)::text AS arg_modes_json, \
