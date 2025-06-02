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
