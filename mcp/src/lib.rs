use qail_core::ast::{CageKind, Condition, Qail};
use qail_core::fmt::Formatter;
use qail_core::migrate::schema::{IndexMethod, Schema};
use qail_core::migrate::{FkAction, parse_qail};
use qail_core::transpiler::{Dialect, ToSql, ToSqlParameterized};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

const PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "qail-mcp";
const SERVER_TITLE: &str = "QAIL AST Kernel MCP";

#[derive(Debug)]
struct McpError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl McpError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
            data: None,
        }
    }

    fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("Method not found: {method}"),
            data: None,
        }
    }
}

/// Run the QAIL MCP server over newline-delimited JSON-RPC stdio.
pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }

        if let Some(response) = handle_rpc(&line) {
            writeln!(stdout, "{response}")?;
            stdout.flush()?;
        }
    }

    Ok(())
}

/// Handle one JSON-RPC message and return the serialized response, if any.
///
/// This is the transport-independent entry point: [`run_stdio`] wraps it for
/// newline-delimited stdio, and the `qail-wasm` crate exports it directly so the
/// remote HTTP server runs the exact same dispatch with no reimplementation.
///
/// Returns `None` for notifications (messages without an `id`), which have no
/// response by JSON-RPC definition. Over HTTP that maps to `202 Accepted`.
pub fn handle_rpc(line: &str) -> Option<String> {
    let response = match serde_json::from_str::<Value>(line) {
        Ok(message) => handle_message(message)?,
        Err(err) => error_response(Value::Null, -32700, format!("Parse error: {err}"), None),
    };

    // A JSON-RPC envelope of plain `Value`s cannot fail to serialize.
    Some(serde_json::to_string(&response).unwrap_or_else(|err| {
        format!(
            r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32603,"message":"Serialization failed: {err}"}}}}"#
        )
    }))
}

fn handle_message(message: Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return id.map(|id| error_response(id, -32600, "Invalid request: missing method", None));
    };

    let id = id?;

    // JSON-RPC 2.0 requires the version marker on every message. Accepting a
    // message without it (or with "1.0") would answer a request this server
    // does not actually speak.
    match message.get("jsonrpc").and_then(Value::as_str) {
        Some("2.0") => {}
        Some(other) => {
            return Some(error_response(
                id,
                -32600,
                format!("Invalid request: jsonrpc must be \"2.0\", got \"{other}\""),
                None,
            ));
        }
        None => {
            return Some(error_response(
                id,
                -32600,
                "Invalid request: missing \"jsonrpc\": \"2.0\"",
                None,
            ));
        }
    }

    // JSON-RPC restricts id to a string or a number. Objects, arrays and
    // booleans are not valid identifiers, and echoing one back would propagate
    // the client's error rather than reporting it.
    if !(id.is_string() || id.is_number()) {
        return Some(error_response(
            Value::Null,
            -32600,
            "Invalid request: id must be a string or a number",
            None,
        ));
    }

    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => validate_initialize(&params).map(|()| initialize_result(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => handle_tool_call(&params),
        "resources/list" => Ok(json!({ "resources": resources() })),
        "resources/read" => handle_resource_read(&params),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
