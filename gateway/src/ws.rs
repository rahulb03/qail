//! WebSocket subscription handler
//!
//! Provides real-time data subscriptions via PostgreSQL LISTEN/NOTIFY.

use axum::{
    extract::{State, ws::WebSocketUpgrade},
    http::{
        HeaderMap, Uri,
        header::{AUTHORIZATION, HeaderValue},
    },
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

use crate::GatewayState;
use crate::auth::{ensure_request_auth, extract_auth_for_state};

mod listener;
mod message;
mod session;

/// Messages sent from the WebSocket client to the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WsClientMessage {
    /// Subscribe to a PostgreSQL NOTIFY channel.
    #[serde(rename = "subscribe")]
    Subscribe {
        /// Channel name to subscribe to (scoped per tenant).
        channel: String,
    },

    /// Unsubscribe from a previously subscribed channel.
    #[serde(rename = "unsubscribe")]
    Unsubscribe {
        /// Channel name to unsubscribe from.
        channel: String,
    },

    /// Execute a one-shot Qail query over the WebSocket.
    #[serde(rename = "query")]
    Query {
        /// Qail query string (e.g., `"get orders"`).
        qail: String,
    },

    /// Live query: execute query now, then re-execute on table changes
    #[serde(rename = "live_query")]
    LiveQuery {
        /// Qail query string (e.g., "get orders")
        qail: String,
        /// Table to watch for changes (auto-subscribes to PG NOTIFY)
        table: String,
        /// Fallback polling interval in ms (0 = NOTIFY only)
        #[serde(default)]
        interval_ms: u64,
    },

    /// Stop a live query
    #[serde(rename = "stop_live_query")]
    StopLiveQuery {
        /// Table whose live query should be stopped.
        table: String,
    },

    /// Keep-alive ping.
    #[serde(rename = "ping")]
    Ping,
}

/// Messages sent from the server to the WebSocket client.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum WsServerMessage {
    /// Acknowledgement that a channel subscription was created.
    #[serde(rename = "subscribed")]
    Subscribed {
        /// The subscribed channel name.
        channel: String,
    },

    /// Acknowledgement that a channel subscription was removed.
    #[serde(rename = "unsubscribed")]
    Unsubscribed {
        /// The unsubscribed channel name.
        channel: String,
    },

    /// A PostgreSQL NOTIFY event on a subscribed channel.
    #[serde(rename = "notification")]
    Notification {
        /// Channel that triggered the notification.
        channel: String,
        /// Notification payload string.
        payload: String,
    },

    /// Query result returned in response to a `Query` message.
    #[serde(rename = "result")]
    Result {
        /// Rows returned by the query.
        rows: Vec<serde_json::Value>,
        /// Number of rows returned.
        count: usize,
    },

    /// Error message sent to the client.
    #[serde(rename = "error")]
    Error {
        /// Human-readable error description.
        message: String,
    },

    /// Live query update — pushed when subscribed query data changes
    #[serde(rename = "live_query_update")]
    LiveQueryUpdate {
        /// Table being watched.
        table: String,
        /// Current result set.
        rows: Vec<serde_json::Value>,
        /// Number of rows in this snapshot.
        count: usize,
        /// Monotonically increasing sequence number
        seq: u64,
    },

    /// Keep-alive pong response.
    #[serde(rename = "pong")]
    Pong,
}

const WS_ERR_DB_UNAVAILABLE: &str = "Database connection unavailable";
const WS_ERR_DB_UNAVAILABLE_UNSUBSCRIBE: &str = "Database connection unavailable for unsubscribe";
const WS_ERR_LIVE_QUERY_SUB_FAILED: &str = "Live query subscription failed";
const WS_ERR_LIVE_QUERY_STOPPED_DB_UNAVAILABLE: &str = "Live query stopped: database unavailable";
const WS_ERR_LIVE_QUERY_UNSUB_FAILED: &str = "Live query unsubscribe failed";
const WS_OUTBOX_CAPACITY: usize = 32;
const WS_MAX_SUBSCRIPTIONS_PER_CONNECTION: usize = 50;
const WS_MIN_LIVE_QUERY_INTERVAL_MS: u64 = 1000;
const WS_MAX_MESSAGE_BYTES: usize = 64 * 1024;
const WS_LISTENER_RETRY_MS: u64 = 500;

fn auth_headers_for_ws<'a>(
    headers: &'a HeaderMap,
    uri: &Uri,
    allow_query_token: bool,
) -> std::borrow::Cow<'a, HeaderMap> {
    if headers.contains_key(AUTHORIZATION) {
        return std::borrow::Cow::Borrowed(headers);
    }
    if !allow_query_token {
        return std::borrow::Cow::Borrowed(headers);
    }

    let token = uri.query().and_then(|q| {
        url::form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "access_token")
            .map(|(_, v)| v.into_owned())
    });

    if let Some(token) = token
        && let Ok(value) = HeaderValue::from_str(&format!("Bearer {}", token))
    {
        let mut auth_headers = headers.clone();
        auth_headers.insert(AUTHORIZATION, value);
        return std::borrow::Cow::Owned(auth_headers);
    }

    std::borrow::Cow::Borrowed(headers)
}
const WS_LISTENER_CMD_TIMEOUT_MS: u64 = 3000;
const WS_LISTENER_UNAVAILABLE_NOTICE_MS: u64 = 5000;
const WS_NOTIFY_QUEUE_CAPACITY: usize = 256;

enum ListenControl {
    Listen {
        channel: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Unlisten {
        channel: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
struct ListenerNotification {
    channel: String,
    payload: String,
}

struct WsConnectionState {
    subscribed_channels: Vec<String>,
    manual_subscriptions: std::collections::HashSet<String>,
    channel_refcounts: std::collections::HashMap<String, usize>,
    live_query_tasks: std::collections::HashMap<String, tokio::task::JoinHandle<()>>,
    live_query_triggers: std::collections::HashMap<String, mpsc::Sender<()>>,
    live_query_channels: std::collections::HashMap<String, String>,
}

fn tracked_channel_count(conn_state: &WsConnectionState) -> usize {
    conn_state.channel_refcounts.len()
}

fn increment_channel_refcount(conn_state: &mut WsConnectionState, channel: &str) {
    let entry = conn_state
        .channel_refcounts
        .entry(channel.to_string())
        .or_insert(0);
    *entry = entry.saturating_add(1);
    if *entry == 1 {
        conn_state.subscribed_channels.push(channel.to_string());
    }
}

fn decrement_channel_refcount(conn_state: &mut WsConnectionState, channel: &str) -> bool {
    match conn_state.channel_refcounts.get_mut(channel) {
        Some(count) if *count > 1 => {
            *count -= 1;
            false
        }
        Some(_) => {
            conn_state.channel_refcounts.remove(channel);
            conn_state.subscribed_channels.retain(|c| c != channel);
            true
        }
        None => false,
    }
}

/// Manual `subscribe` channel: derived in core so producers
/// (`Qail::notify_scoped`) and this listener share one naming algorithm.
/// Rejects the reserved `qail_table_`/`qail_lq_` live_query namespaces.
pub(super) fn build_manual_notify_channel(
    scope: qail_core::rls::channel::ChannelScope,
    id: &str,
    channel_fragment: &str,
) -> Result<String, String> {
    qail_core::rls::channel::scoped_channel_in(scope, id, channel_fragment)
}

