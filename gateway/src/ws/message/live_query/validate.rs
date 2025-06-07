use std::sync::Arc;

use qail_core::ast::Action;
use tokio::sync::mpsc;

use crate::GatewayState;
use crate::auth::AuthContext;

use super::super::super::{WS_ERR_DB_UNAVAILABLE, WsServerMessage};
use super::PreparedLiveQuery;

pub(super) async fn prepare_live_query(
    qail: &str,
    table: &str,
    state: &Arc<GatewayState>,
    tx: &mpsc::Sender<WsServerMessage>,
    auth: &AuthContext,
) -> Option<PreparedLiveQuery> {
    let mut cmd = match qail_core::parser::parse(qail) {
        Ok(cmd) => cmd,
        Err(e) => {
            let _ = tx
                .send(WsServerMessage::Error {
                    message: format!("Parse error: {}", e),
                })
                .await;
            return None;
        }
    };

    if !matches!(cmd.action, Action::Get) {
        let _ = tx
            .send(WsServerMessage::Error {
                message: format!(
                    "Action {:?} is not allowed on WebSocket live_query",
                    cmd.action
                ),
            })
            .await;
        return None;
    }
    if let Err(e) = crate::handler::query::reject_non_read_action(&cmd, "WebSocket live_query") {
        let _ = tx
            .send(WsServerMessage::Error {
                message: e.message.clone(),
            })
            .await;
        return None;
    }

    if state.schema.table(table).is_none() {
        let _ = tx
            .send(WsServerMessage::Error {
                message: format!(
                    "Unknown table: '{}'. Live queries require a valid table name.",
                    table
                ),
            })
            .await;
        return None;
    }

    if cmd.table != table {
        let _ = tx
            .send(WsServerMessage::Error {
                message: format!(
                    "Live query table mismatch: message table '{}' does not match query table '{}'",
                    table, cmd.table
                ),
            })
            .await;
        return None;
    }

    let tenant_guard_plan =
        match crate::tenant_guard::prepare_tenant_guarded_query(state.as_ref(), auth, &mut cmd) {
            Ok(column) => column,
            Err(e) => {
                let _ = tx
                    .send(WsServerMessage::Error {
                        message: e.to_string(),
                    })
                    .await;
                return None;
            }
        };

    if !crate::handler::is_query_allowed(&state.allow_list, &cmd) {
        tracing::warn!("WS LiveQuery rejected by allow-list: {}", qail);
        let _ = tx
            .send(WsServerMessage::Error {
                message: "Query not in allow-list".to_string(),
            })
            .await;
        return None;
    }

    if let Err(e) = state.policy_engine.apply_policies(auth, &mut cmd) {
        tracing::warn!("WS LiveQuery policy error: {}", e);
        let _ = tx
            .send(WsServerMessage::Error {
                message: "Access denied by policy".to_string(),
            })
            .await;
        return None;
    }

    if let Some(ref plan) = tenant_guard_plan
        && plan.verify_rows
        && let Err(e) = crate::tenant_guard::ensure_verifiable_tenant_projection(&cmd, &plan.column)
    {
        let _ = tx
            .send(WsServerMessage::Error {
                message: e.to_string(),
            })
            .await;
