use axum::{extract::State, response::Json};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::middleware::ApiError;

use super::types::pg_type_to_openapi;

/// GET /api/_openapi — Auto-generated OpenAPI 3.0.3 spec
///
/// Generates a complete OpenAPI specification from the schema registry.
pub(crate) async fn openapi_spec_handler(
    headers: axum::http::HeaderMap,
    State(state): State<Arc<GatewayState>>,
) -> Result<Json<Value>, ApiError> {
    let auth = authenticate_request(state.as_ref(), &headers).await?;
    if !auth.is_authenticated() {
        return Err(ApiError::auth_error(
            "Authentication required for OpenAPI spec",
        ));
    }
    if !auth.can_use_branching() {
        return Err(ApiError::forbidden(
            "Platform administrator role required for OpenAPI spec",
        ));
    }
    let tables = state.schema.tables();
    let mut paths = serde_json::Map::new();
    let mut schemas = serde_json::Map::new();

    for (name, table) in tables {
        let mut properties = serde_json::Map::new();
        let mut required_cols = Vec::new();

        for col in &table.columns {
            let oas_type = pg_type_to_openapi(&col.pg_type);
            properties.insert(col.name.clone(), json!(oas_type));
            if !col.nullable && !col.has_default {
                required_cols.push(Value::String(col.name.clone()));
            }
        }

        schemas.insert(
            name.clone(),
            json!({
                "type": "object",
                "properties": properties,
                "required": required_cols,
            }),
        );

        let list_path = format!("/api/{}", name);
        paths.insert(list_path, json!({
            "get": {
                "summary": format!("List {}", name),
                "tags": [name],
                "parameters": [
                    {"name": "limit", "in": "query", "schema": {"type": "integer", "default": 50}},
                    {"name": "offset", "in": "query", "schema": {"type": "integer", "default": 0}},
                    {"name": "sort", "in": "query", "schema": {"type": "string"}, "description": "col:asc,col:desc"},
                    {"name": "select", "in": "query", "schema": {"type": "string"}, "description": "col1,col2"},
                    {"name": "expand", "in": "query", "schema": {"type": "string"}, "description": "FK relation to expand"},
                    {"name": "distinct", "in": "query", "schema": {"type": "string"}, "description": "col1,col2"},
                ],
                "responses": {
                    "200": {
                        "description": "Success",
                        "content": {"application/json": {"schema": {
                            "type": "object",
                            "properties": {
                                "data": {"type": "array", "items": {"$ref": format!("#/components/schemas/{}", name)}},
                                "count": {"type": "integer"},
                                "limit": {"type": "integer"},
                                "offset": {"type": "integer"},
                            }
                        }}}
                    },
                    "503": {"$ref": "#/components/responses/PoolBackpressure"}
                }
            },
            "post": {
                "summary": format!("Create {}", name),
                "tags": [name],
                "requestBody": {
                    "content": {"application/json": {"schema": {"$ref": format!("#/components/schemas/{}", name)}}}
                },
                "parameters": [
                    {"name": "returning", "in": "query", "schema": {"type": "string"}, "description": "* or col1,col2"},
                    {"name": "on_conflict", "in": "query", "schema": {"type": "string"}, "description": "Upsert conflict column"},
                ],
                "responses": {
                    "201": {"description": "Created"},
                    "503": {"$ref": "#/components/responses/PoolBackpressure"},
                }
            }
        }));

        if let Some(ref pk) = table.primary_key {
            let id_path = format!("/api/{}/{{{}}}", name, pk);
            paths.insert(id_path, json!({
                "get": {
                    "summary": format!("Get {} by {}", name, pk),
                    "tags": [name],
                    "parameters": [
                        {"name": pk, "in": "path", "required": true, "schema": {"type": "string"}}
                    ],
                    "responses": {
                        "200": {"description": "Success"},
                        "503": {"$ref": "#/components/responses/PoolBackpressure"}
                    }
                },
                "patch": {
                    "summary": format!("Update {} by {}", name, pk),
                    "tags": [name],
                    "parameters": [
                        {"name": pk, "in": "path", "required": true, "schema": {"type": "string"}}
                    ],
                    "requestBody": {
                        "content": {"application/json": {"schema": {"$ref": format!("#/components/schemas/{}", name)}}}
                    },
                    "responses": {
                        "200": {"description": "Updated"},
                        "503": {"$ref": "#/components/responses/PoolBackpressure"}
                    }
                },
                "delete": {
                    "summary": format!("Delete {} by {}", name, pk),
                    "tags": [name],
                    "parameters": [
                        {"name": pk, "in": "path", "required": true, "schema": {"type": "string"}}
                    ],
                    "responses": {
                        "204": {"description": "Deleted"},
                        "503": {"$ref": "#/components/responses/PoolBackpressure"}
                    }
                }
            }));
        }
    }
