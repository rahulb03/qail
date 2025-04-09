use super::super::{RpcFunctionName, build_rpc_bound_sql};
use super::matcher::{
    format_signature_brief, select_matching_rpc_signature, signature_matches_call_shape,
};
use super::parse::{parse_rpc_signatures, rpc_signature_lookup_query};
use crate::GatewayState;
use crate::middleware::ApiError;
use crate::server::RpcCallableSignature;
use serde_json::Value;
use std::sync::Arc;

const RPC_SIGNATURE_PROBE_SAVEPOINT: &str = "qail_rpc_signature_probe";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum RpcExecutionMode {
    Rows,
    Void,
    Unknown,
}

impl RpcExecutionMode {
    fn from_signature(signature: &RpcCallableSignature) -> Self {
        if signature.result_type.trim().eq_ignore_ascii_case("void") {
            Self::Void
        } else {
            Self::Rows
        }
    }
}

#[derive(Debug, Clone)]
pub(in super::super) struct RpcSignatureContract {
    pub execution_mode: RpcExecutionMode,
    pub signature: Option<RpcCallableSignature>,
}

fn available_overloads(signatures: &[RpcCallableSignature]) -> String {
    signatures
        .iter()
        .map(format_signature_brief)
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_rpc_probe_candidate_rejection(err: &qail_pg::PgError) -> bool {
    let Some(server) = err.server_error() else {
        return false;
    };

    let code = server.code.trim();
    code.starts_with("22")
        || matches!(
            code,
            // Overload/type-resolution failures.
            "42725"
                | "42804"
                | "42846"
                | "42P08"
                | "42P18"
                // Preserve legacy behavior for defensive void-context mismatches.
                | "42809"
        )
}

async fn release_rpc_signature_probe(
    conn: &mut qail_pg::PooledConnection,
) -> Result<(), qail_pg::PgError> {
    conn.release_savepoint(RPC_SIGNATURE_PROBE_SAVEPOINT).await
}

async fn rollback_rpc_signature_probe(
    conn: &mut qail_pg::PooledConnection,
) -> Result<(), qail_pg::PgError> {
    conn.rollback_to(RPC_SIGNATURE_PROBE_SAVEPOINT).await?;
    conn.release_savepoint(RPC_SIGNATURE_PROBE_SAVEPOINT).await
}

async fn probe_rpc_signature_candidate(
    conn: &mut qail_pg::PooledConnection,
    function_name: &RpcFunctionName,
    args: Option<&Value>,
    signature: &RpcCallableSignature,
) -> Result<bool, qail_pg::PgError> {
    let scalar_context = signature.result_type.trim().eq_ignore_ascii_case("void");
    let Ok(query) = build_rpc_bound_sql(function_name, args, Some(signature), scalar_context)
    else {
        return Ok(false);
    };

    if query.param_type_oids.len() != query.params.len() || query.param_type_oids.contains(&0) {
        return Ok(false);
    }

    conn.savepoint(RPC_SIGNATURE_PROBE_SAVEPOINT).await?;
    match conn
        .probe_query_with_param_types(&query.sql, &query.param_type_oids, &query.params)
        .await
    {
        Ok(()) => {
            release_rpc_signature_probe(conn).await?;
            Ok(true)
        }
        Err(err) if is_rpc_probe_candidate_rejection(&err) => {
            rollback_rpc_signature_probe(conn).await?;
            Ok(false)
        }
        Err(err) => {
            let _ = rollback_rpc_signature_probe(conn).await;
            Err(err)
        }
    }
}

async fn probe_rpc_overload_resolution(
    conn: &mut qail_pg::PooledConnection,
    function_name: &RpcFunctionName,
    args: Option<&Value>,
    signatures: &[RpcCallableSignature],
) -> Result<Option<RpcCallableSignature>, ApiError> {
    let candidates: Vec<&RpcCallableSignature> = signatures
        .iter()
        .filter(|sig| signature_matches_call_shape(sig, args))
        .collect();

    if candidates.is_empty() {
        crate::metrics::record_rpc_signature_rejection("no_match");
        return Ok(None);
    }

    let mut matched: Vec<&RpcCallableSignature> = Vec::new();
    for signature in candidates {
        match probe_rpc_signature_candidate(conn, function_name, args, signature).await {
            Ok(true) => matched.push(signature),
