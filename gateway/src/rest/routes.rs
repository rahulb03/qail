use std::sync::Arc;

use axum::{
    Router,
    routing::{get, post},
};

use crate::GatewayState;

use super::{branch, devex, explain, handlers, nested};

pub(super) fn auto_rest_routes(state: Arc<GatewayState>) -> Router<Arc<GatewayState>> {
    let mut router: Router<Arc<GatewayState>> = Router::new();
    let table_names: Vec<String> = state
        .schema
        .table_names()
        .iter()
        .map(|s| s.to_string())
        .collect();

    // ── Manifest collection ─────────────────────────────────────────
    let mut manifest_tables: Vec<serde_json::Value> = Vec::new();

    for table_name in &table_names {
        // SECURITY: Check table accessibility (allowlist takes precedence over blocklist)
        if !state.allowed_tables.is_empty() {
            // Allowlist mode: only allow listed tables
            if !state.allowed_tables.contains(table_name as &str) {
                tracing::info!(
                    "  AUTO-REST: {} → BLOCKED (not in allowed_tables)",
                    table_name
                );
                manifest_tables.push(serde_json::json!({
                    "table": table_name,
                    "status": "BLOCKED",
                    "reason": "not in allowed_tables",
                    "endpoints": [],
                }));
                continue;
            }
        } else if state.blocked_tables.contains(table_name as &str) {
            // Blocklist mode: block listed tables
            tracing::info!("  AUTO-REST: {} → BLOCKED (in blocked_tables)", table_name);
            manifest_tables.push(serde_json::json!({
                "table": table_name,
                "status": "BLOCKED",
                "reason": "blocked_tables",
                "endpoints": [],
            }));
            continue;
        }

        let table = match state.schema.table(table_name) {
            Some(t) => t,
            None => continue,
        };
        let has_pk = table.primary_key.is_some();
        let path = format!("/api/{}", table_name);

        tracing::info!(
            "  AUTO-REST: {} → GET/POST{}",
            path,
            if has_pk {
                " + GET/PATCH/DELETE :id"
            } else {
                ""
            }
        );

        // Collect endpoints for this table
        let mut endpoints: Vec<serde_json::Value> = vec![
            serde_json::json!({ "path": &path, "methods": ["GET", "POST"] }),
            serde_json::json!({ "path": format!("{}/aggregate", path), "methods": ["GET"] }),
            serde_json::json!({ "path": format!("{}/_explain", path), "methods": ["GET"] }),
        ];

        // GET /api/{table} — list
        // POST /api/{table} — create
        router = router.route(
            &path,
            get(handlers::list_handler).post(handlers::create_handler),
        );

        // GET /api/{table}/aggregate — aggregation
        let agg_path = format!("/api/{}/aggregate", table_name);

        // GET /api/{table}/_explain — explain query plan
        let explain_path = format!("/api/{}/_explain", table_name);
        router = router.route(&explain_path, get(explain::explain_handler));
        router = router.route(&agg_path, get(handlers::aggregate_handler));

        if has_pk {
            let id_path = format!("/api/{}/{{id}}", table_name);
            endpoints.push(serde_json::json!({
                "path": format!("/api/{}/:id", table_name),
                "methods": ["GET", "PATCH", "DELETE"],
            }));

            // GET /api/{table}/:id — get by PK
            // PATCH /api/{table}/:id — update
            // DELETE /api/{table}/:id — delete
            router = router.route(
                &id_path,
                get(handlers::get_by_id_handler)
                    .patch(handlers::update_handler)
                    .delete(handlers::delete_handler),
            );

            // Nested routes: GET /api/{parent}/:id/{child}
            let children = state.schema.children_of(table_name);
            let mut seen_nested = std::collections::HashSet::new();
            for (child_table, _fk_col, _pk_col) in &children {
                // SECURITY: Skip nested routes where child table is not accessible
                let child_blocked = if !state.allowed_tables.is_empty() {
                    !state.allowed_tables.contains(child_table as &str)
                } else {
                    state.blocked_tables.contains(child_table as &str)
                };
                if child_blocked {
                    let reason = if !state.allowed_tables.is_empty() {
                        "child not in allowed_tables"
                    } else {
                        "child in blocked_tables"
                    };
                    tracing::info!(
                        "  AUTO-REST nested: /api/{}/{{id}}/{} → BLOCKED ({})",
                        table_name,
                        child_table,
                        reason
