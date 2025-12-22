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
