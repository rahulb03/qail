use std::sync::Arc;

use axum::{extract::State, http::HeaderMap, response::Json};

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::middleware::ApiError;

use super::{
    SavepointRequest, SavepointResponse, TxnBeginResponse, TxnEndResponse, extract_txn_id,
    reject_ddl_in_transaction, txn_err_to_api,
};

fn run_savepoint_action<'a>(
    session: &'a mut crate::transaction::TransactionSession,
    action: String,
    name: String,
) -> std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<(), crate::transaction::TransactionError>>
            + Send
            + 'a,
    >,
> {
    Box::pin(async move {
        let conn = session
            .conn
            .as_mut()
            .ok_or(crate::transaction::TransactionError::SessionNotFound)?;
        match action.as_str() {
            "create" => conn.savepoint(&name).await.map_err(|e: qail_pg::PgError| {
                crate::transaction::TransactionError::Database(e.to_string())
            }),
            "rollback" => {
                let result = conn
                    .rollback_to(&name)
                    .await
                    .map_err(|e: qail_pg::PgError| {
                        crate::transaction::TransactionError::Database(e.to_string())
                    });
                if result.is_ok() {
                    session.pg_aborted = false;
                }
                result
            }
            "release" => conn
                .release_savepoint(&name)
                .await
                .map_err(|e: qail_pg::PgError| {
                    crate::transaction::TransactionError::Database(e.to_string())
                }),
            _ => Err(crate::transaction::TransactionError::Rejected(format!(
                "Invalid savepoint action '{}'. Use 'create', 'rollback', or 'release'",
                action
            ))),
        }
    })
}

fn validate_savepoint_action(action: &str) -> Result<(), ApiError> {
    match action {
        "create" | "rollback" | "release" => Ok(()),
        _ => Err(ApiError::bad_request(
            "TXN_REJECTED",
            format!(
                "Invalid savepoint action '{}'. Use 'create', 'rollback', or 'release'",
                action
            ),
        )),
    }
}

fn validate_savepoint_name(name: &str) -> Result<(), ApiError> {
    if name.is_empty() || name.len() > 63 {
        return Err(ApiError::bad_request(
            "INVALID_SAVEPOINT_NAME",
            "Savepoint name must be 1-63 characters",
        ));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(ApiError::bad_request(
            "INVALID_SAVEPOINT_NAME",
            "Savepoint name must use ASCII alphanumeric characters or underscores",
        ));
    }
    Ok(())
}

fn txn_table_name(table_ref: &str) -> String {
    table_ref
        .split_whitespace()
        .next()
        .unwrap_or(table_ref)
        .trim_matches('"')
        .to_string()
}

fn txn_action_mutates(action: qail_core::ast::Action) -> bool {
    matches!(
        action,
        qail_core::ast::Action::Add
            | qail_core::ast::Action::Set
            | qail_core::ast::Action::Del
            | qail_core::ast::Action::Over
            | qail_core::ast::Action::Put
            | qail_core::ast::Action::Upsert
            | qail_core::ast::Action::Merge
    )
}

fn push_unique_table(tables: &mut Vec<String>, table_ref: &str) {
    let table = txn_table_name(table_ref);
    if !table.is_empty() && !tables.iter().any(|existing| existing == &table) {
        tables.push(table);
    }
}

fn collect_txn_mutated_tables(cmd: &qail_core::ast::Qail, tables: &mut Vec<String>) {
    if txn_action_mutates(cmd.action) {
        push_unique_table(tables, &cmd.table);
    }

    for cte in &cmd.ctes {
        collect_txn_mutated_tables(&cte.base_query, tables);
        if let Some(ref recursive_query) = cte.recursive_query {
            collect_txn_mutated_tables(recursive_query, tables);
        }
    }

    if let Some(ref source_query) = cmd.source_query {
        collect_txn_mutated_tables(source_query, tables);
    }

    for (_, set_query) in &cmd.set_ops {
        collect_txn_mutated_tables(set_query, tables);
    }
}

fn txn_mutated_tables(cmd: &qail_core::ast::Qail) -> Vec<String> {
    let mut tables = Vec::new();
    collect_txn_mutated_tables(cmd, &mut tables);
    tables
}

/// `POST /txn/begin` — Start a new transaction session.
///
/// Acquires a connection from the pool. The RLS checkout opens the transaction
/// that pins tenant-local settings for subsequent statements.
/// Returns a session ID to use in subsequent `/txn/*` requests.
pub async fn txn_begin(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
) -> Result<Json<TxnBeginResponse>, ApiError> {
    let auth = authenticate_request(&state, &headers).await?;

    let tenant_id = auth.tenant_id.clone().unwrap_or_default();
    let user_id = Some(auth.user_id.clone());

    let limits = state.config.effective_limits(&auth.role);

    let txn_id = state
        .create_txn_session_guarded(
            &auth,
            tenant_id,
            user_id,
            limits.statement_timeout_ms,
            limits.lock_timeout_ms,
        )
        .await
        .map_err(txn_err_to_api)?;

    Ok(Json(TxnBeginResponse { txn_id }))
}

/// `POST /txn/query` — Execute a query within an existing transaction session.
///
/// Requires `X-Transaction-Id` header. The query runs on the pinned connection
/// bound to that session with full RLS context.
pub async fn txn_query(
    State(state): State<Arc<GatewayState>>,
    extensions: axum::http::Extensions,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Result<Json<crate::handler::QueryResponse>, ApiError> {
    let auth = authenticate_request(&state, &headers).await?;
    let txn_id = extract_txn_id(&headers)?;
    let tenant_id = auth.tenant_id.clone().unwrap_or_default();
    let auth_fingerprint = auth.transaction_scope_fingerprint();
    let body = axum::body::to_bytes(request.into_body(), state.config.max_request_body_bytes)
        .await
        .map_err(|e| ApiError::parse_error(e.to_string()))?;
    let query_text = std::str::from_utf8(&body)
        .map_err(|e| ApiError::parse_error(format!("Request body is not valid UTF-8: {}", e)))?
