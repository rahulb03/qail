use super::*;
use crate::server::RpcCallableSignature;

const RPC_RESULT_PROBE_SAVEPOINT: &str = "qail_rpc_result_probe";

fn is_rpc_void_context_error(err: &qail_pg::PgError) -> bool {
    let Some(server) = err.server_error() else {
        return false;
    };

    let message = server.message.to_ascii_lowercase();
    server.code.eq_ignore_ascii_case("42809")
        || (message.contains("void") && message.contains("cannot accept type"))
        || message.contains("function returning void")
}

fn query_has_typed_params(query: &super::RpcBoundQuery) -> bool {
    query.param_type_oids.len() == query.params.len() && !query.param_type_oids.contains(&0)
}

async fn execute_rpc_rows(
    conn: &mut qail_pg::PooledConnection,
    query: &super::RpcBoundQuery,
    result_format: qail_pg::ResultFormat,
) -> Result<Vec<qail_pg::PgRow>, qail_pg::PgError> {
    if query_has_typed_params(query) {
        conn.query_rows_with_param_types_with_format(
            &query.sql,
            &query.param_type_oids,
            &query.params,
            result_format,
        )
        .await
    } else {
        conn.query_rows_with_params_with_format(&query.sql, &query.params, result_format)
            .await
    }
}

async fn release_rpc_result_probe(
    conn: &mut qail_pg::PooledConnection,
) -> Result<(), qail_pg::PgError> {
    conn.release_savepoint(RPC_RESULT_PROBE_SAVEPOINT).await
}

async fn rollback_rpc_result_probe(
    conn: &mut qail_pg::PooledConnection,
) -> Result<(), qail_pg::PgError> {
    conn.rollback_to(RPC_RESULT_PROBE_SAVEPOINT).await?;
    conn.release_savepoint(RPC_RESULT_PROBE_SAVEPOINT).await
}

fn scalar_arg_matches_tenant(value: &Value, tenant_id: &str) -> bool {
    match value {
        Value::String(s) => s == tenant_id,
        Value::Number(n) => n.to_string() == tenant_id,
        Value::Bool(b) => b.to_string() == tenant_id,
        Value::Null | Value::Array(_) | Value::Object(_) => false,
    }
}

fn rpc_tenant_arg_index(
    signature: Option<&RpcCallableSignature>,
    tenant_column: &str,
) -> Option<usize> {
    signature.and_then(|signature| {
        signature.arg_names.iter().position(|name| {
            name.as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(tenant_column))
        })
    })
}

fn rpc_args_need_signature_for_tenant_boundary(args: Option<&Value>) -> bool {
    matches!(
        args,
        Some(Value::Array(_))
            | Some(Value::String(_))
            | Some(Value::Number(_))
            | Some(Value::Bool(_))
            | Some(Value::Null)
    )
}

fn enforce_rpc_tenant_arg_boundary(
    args: Option<&Value>,
    signature: Option<&RpcCallableSignature>,
    tenant_id: Option<&str>,
    tenant_column: &str,
    function_name: &str,
) -> Result<(), ApiError> {
    let Some(tenant_id) = tenant_id else {
        return Ok(());
    };
    let tenant_column = tenant_column.trim().to_ascii_lowercase();
    if tenant_column.is_empty() {
        return Ok(());
    }

    if signature.is_none() && rpc_args_need_signature_for_tenant_boundary(args) {
        return Err(ApiError::forbidden(format!(
            "Tenant-scoped RPC '{}' requires signature validation for positional or scalar arguments",
            function_name
        )));
    }

    let tenant_arg_index = rpc_tenant_arg_index(signature, &tenant_column);
