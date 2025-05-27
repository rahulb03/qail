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
    COALESCE((\
        SELECT jsonb_agg((arg_oid)::regtype::text ORDER BY ord) \
        FROM unnest(\
            CASE \
                WHEN p.pronargs = 0 THEN ARRAY[]::oid[] \
                ELSE string_to_array(BTRIM(p.proargtypes::text), ' ')::oid[] \
            END\
        ) WITH ORDINALITY AS args(arg_oid, ord)\
    ), '[]'::jsonb)::text AS arg_types_json, \
    pg_catalog.pg_get_function_identity_arguments(p.oid) AS identity_args, \
    pg_catalog.pg_get_function_result(p.oid) AS result_type \
FROM pg_catalog.pg_proc p \
JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
WHERE p.prokind = 'f' \
  AND n.nspname NOT IN ('pg_catalog'::name, 'information_schema'::name) \
  AND LOWER(n.nspname::text || '.' || p.proname::text) = ANY($1::text[]) \
ORDER BY n.nspname, p.proname, p.oid \
LIMIT $2::int8";

fn encode_pg_text_array(values: &[String]) -> Vec<u8> {
    let mut out = String::from("{");
    for (idx, value) in values.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('"');
        for ch in value.chars() {
            if ch == '"' || ch == '\\' {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
    }
    out.push('}');
    out.into_bytes()
}

fn rpc_contract_catalog_query(allowed_rpc_names: &[String]) -> RpcContractCatalogQuery {
    RpcContractCatalogQuery {
        sql: RPC_CONTRACT_CATALOG_SQL,
        params: vec![
            Some(encode_pg_text_array(allowed_rpc_names)),
            Some(
                rpc_contract_catalog_row_limit(allowed_rpc_names.len())
                    .to_string()
                    .into_bytes(),
            ),
        ],
    }
}

fn required_non_negative_usize(
    row: &qail_pg::PgRow,
    name: &str,
    idx: usize,
    label: &str,
) -> Result<usize, ApiError> {
    let value = row
        .try_get_by_name::<i32>(name)
        .ok()
        .or_else(|| row.get_i32(idx))
        .ok_or_else(|| ApiError::internal(format!("Invalid RPC {} metadata", label)))?;
    usize::try_from(value)
        .map_err(|_| ApiError::internal(format!("Invalid negative RPC {} metadata", label)))
}

fn required_bool(
    row: &qail_pg::PgRow,
    name: &str,
    idx: usize,
    label: &str,
) -> Result<bool, ApiError> {
    row.try_get_by_name::<bool>(name)
        .ok()
        .or_else(|| row.get_bool(idx))
        .ok_or_else(|| ApiError::internal(format!("Invalid RPC {} metadata", label)))
}

fn required_string(
    row: &qail_pg::PgRow,
    name: &str,
    idx: usize,
    label: &str,
) -> Result<String, ApiError> {
    row.try_get_by_name::<String>(name)
        .ok()
        .or_else(|| row.get_string(idx))
        .ok_or_else(|| ApiError::internal(format!("Invalid RPC {} metadata", label)))
}

fn rpc_contract_from_row(
    row: &qail_pg::PgRow,
