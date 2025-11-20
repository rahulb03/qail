use super::super::RpcFunctionName;
use super::types::normalize_pg_type_name;
use crate::middleware::ApiError;
use crate::server::RpcCallableSignature;

pub(super) struct RpcSignatureLookupQuery {
    pub sql: &'static str,
    pub params: Vec<Option<Vec<u8>>>,
}

const RPC_SIGNATURE_LOOKUP_SQL: &str = "\
SELECT \
    p.pronargs::int4 AS total_args, \
    p.pronargdefaults::int4 AS default_args, \
    (p.provariadic <> 0) AS is_variadic, \
    CASE WHEN p.provariadic = 0 THEN NULL ELSE p.provariadic::int8 END AS variadic_element_oid, \
    COALESCE(to_jsonb(COALESCE(p.proargnames, ARRAY[]::text[])), '[]'::jsonb)::text AS arg_names_json, \
    COALESCE(to_jsonb(COALESCE(p.proargmodes, ARRAY[]::\"char\"[])), '[]'::jsonb)::text AS arg_modes_json, \
    COALESCE((\
        SELECT jsonb_agg((arg_oid)::int8 ORDER BY ord) \
        FROM unnest(\
            CASE \
                WHEN p.pronargs = 0 THEN ARRAY[]::oid[] \
                ELSE string_to_array(BTRIM(p.proargtypes::text), ' ')::oid[] \
            END\
        ) WITH ORDINALITY AS args(arg_oid, ord)\
    ), '[]'::jsonb)::text AS arg_type_oids_json, \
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
  AND n.nspname = $1::name \
  AND p.proname = $2::name \
ORDER BY p.oid";

fn normalize_rpc_arg_name(name: Option<String>) -> Option<String> {
    name.and_then(|raw| {
        let normalized = raw.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        }
    })
}

pub(crate) fn parse_rpc_input_arg_names(
    raw_arg_names_json: &str,
    raw_arg_modes_json: &str,
    total_args: usize,
) -> Result<Vec<Option<String>>, ApiError> {
    let arg_names: Vec<Option<String>> = serde_json::from_str(raw_arg_names_json)
        .map_err(|e| ApiError::internal(format!("Invalid RPC arg name metadata: {}", e)))?;
    let arg_modes: Vec<String> = serde_json::from_str(raw_arg_modes_json)
        .map_err(|e| ApiError::internal(format!("Invalid RPC arg mode metadata: {}", e)))?;

    let mut input_arg_names = if arg_modes.is_empty() {
        arg_names
            .into_iter()
            .take(total_args)
            .map(normalize_rpc_arg_name)
            .collect::<Vec<_>>()
    } else {
        let mut names = Vec::new();
        for (idx, mode) in arg_modes.into_iter().enumerate() {
            let name = arg_names.get(idx).cloned().unwrap_or(None);
            match mode.trim().to_ascii_lowercase().as_str() {
                // PostgreSQL marks callable inputs as IN, INOUT, or VARIADIC.
                "i" | "b" | "v" => names.push(normalize_rpc_arg_name(name)),
                // OUT and TABLE modes are result-only arguments.
                "o" | "t" => {}
                other => {
                    return Err(ApiError::internal(format!(
                        "Invalid RPC arg mode metadata: unknown mode '{}'",
                        other
                    )));
                }
            }
        }
        names
    };

    if input_arg_names.len() < total_args {
        input_arg_names.resize(total_args, None);
    } else if input_arg_names.len() > total_args {
        input_arg_names.truncate(total_args);
    }

    Ok(input_arg_names)
}

pub(super) fn rpc_signature_lookup_query(
    function_name: &RpcFunctionName,
) -> Result<RpcSignatureLookupQuery, ApiError> {
    let Some((schema, function)) = function_name.schema_and_name() else {
        return Err(ApiError::parse_error(
            "rpc_signature_check requires schema-qualified function names",
        ));
    };

    Ok(RpcSignatureLookupQuery {
        sql: RPC_SIGNATURE_LOOKUP_SQL,
        params: vec![
            Some(schema.as_bytes().to_vec()),
            Some(function.as_bytes().to_vec()),
        ],
    })
}

pub(super) fn parse_rpc_signatures(
    rows: &[qail_pg::PgRow],
) -> Result<Vec<RpcCallableSignature>, ApiError> {
    let mut signatures = Vec::with_capacity(rows.len());
    for row in rows {
        let total_args = required_non_negative_usize(row, "total_args", 0, "total_args")?;
        let default_args = required_non_negative_usize(row, "default_args", 1, "default_args")?;
        if default_args > total_args {
            return Err(ApiError::internal(
                "Invalid RPC signature metadata: default_args exceeds total_args",
            ));
        }
        let variadic = required_bool(row, "is_variadic", 2, "is_variadic")?;

        let raw_arg_names_json = required_string(row, "arg_names_json", 4, "arg_names_json")?;
        let raw_arg_modes_json = required_string(row, "arg_modes_json", 5, "arg_modes_json")?;
        let mut arg_names =
            parse_rpc_input_arg_names(&raw_arg_names_json, &raw_arg_modes_json, total_args)?;

        let raw_arg_type_oids =
            required_string(row, "arg_type_oids_json", 6, "arg_type_oids_json")?;
        let arg_type_oids: Vec<u32> = serde_json::from_str(&raw_arg_type_oids)
            .map_err(|e| ApiError::internal(format!("Invalid RPC arg type OID metadata: {}", e)))?;
