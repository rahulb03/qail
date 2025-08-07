use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Json,
};
use qail_core::ast::{Operator, Value as QailValue};
use serde_json::Value;

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::handler::row_to_json;
use crate::middleware::ApiError;
use crate::rest::filters::{apply_sorting, parse_filters_checked, parse_identifier_csv};
use crate::rest::types::{ListParams, ListResponse};

fn parse_nested_search_columns(input: Option<&str>) -> Result<String, String> {
    let cols = parse_identifier_csv(input.unwrap_or("name"))?;
    Ok(cols.join(","))
}

fn nested_parent_probe_cmd(
    parent_table: &str,
    parent_pk_col: &str,
    parent_id: &str,
    tenant_scope: Option<(&str, &str)>,
) -> qail_core::ast::Qail {
    let mut cmd = qail_core::ast::Qail::get(parent_table)
        .filter(
            parent_pk_col,
            Operator::Eq,
            QailValue::String(parent_id.to_string()),
        )
        .limit(1);
    if let Some((scope_column, tenant_id)) = tenant_scope {
        cmd = cmd.filter(
            scope_column,
            Operator::Eq,
            QailValue::String(tenant_id.to_string()),
        );
    }
    cmd
}

/// GET /api/{parent}/:id/{child} — list child rows filtered by parent FK
///
/// Example: `GET /api/users/123/orders` → `get orders[user_id = 123]`
///
/// Supports the same query parameters as the main list handler.
pub(crate) async fn nested_list_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Path(parent_id): Path<String>,
    Query(params): Query<ListParams>,
    request: axum::extract::Request,
) -> Result<Json<ListResponse>, ApiError> {
    let path = request.uri().path().to_string();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();

    // /api/{parent}/{id}/{child}
    if parts.len() < 4 || parts[0] != "api" {
        return Err(ApiError::not_found("nested route"));
    }
    let parent_table = parts[1].to_string();
    let child_table = parts[3].to_string();

    // SECURITY: Block nested access to/from inaccessible tables
    let parent_blocked = if !state.allowed_tables.is_empty() {
        !state.allowed_tables.contains(&parent_table)
    } else {
        state.blocked_tables.contains(&parent_table)
    };
    if parent_blocked {
        return Err(ApiError::forbidden(format!(
            "Table '{}' is not accessible via REST",
            parent_table
        )));
    }
    let child_blocked = if !state.allowed_tables.is_empty() {
        !state.allowed_tables.contains(&child_table)
    } else {
        state.blocked_tables.contains(&child_table)
    };
    if child_blocked {
        return Err(ApiError::forbidden(format!(
            "Table '{}' is not accessible via REST",
            child_table
        )));
    }

    // Look up FK relation: child → parent
    let (fk_col, pk_col) = state
        .schema
        .relation_for(&child_table, &parent_table)
        .ok_or_else(|| {
            ApiError::not_found(format!("No relation: {} → {}", child_table, parent_table))
        })?;

    let auth = authenticate_request(state.as_ref(), &headers).await?;
    let parent_tenant_scope =
        crate::rest::tenant_scope_filter_for_table(state.as_ref(), &auth, &parent_table);
    let tenant_scope =
        crate::rest::tenant_scope_filter_for_table(state.as_ref(), &auth, &child_table);
    let tenant_scope_column = tenant_scope.as_ref().map(|(col, _)| col.as_str());

    let (limit, offset) = params
        .bounded_limit_offset(state.config.max_result_rows)
        .map_err(ApiError::parse_error)?;

    let mut parent_cmd = nested_parent_probe_cmd(
        &parent_table,
        pk_col,
        &parent_id,
        parent_tenant_scope
            .as_ref()
            .map(|(scope_column, tenant_id)| (scope_column.as_str(), tenant_id.as_str())),
    );

    // Build: get child[fk_col = parent_id]
    let mut cmd = qail_core::ast::Qail::get(&child_table).filter(
        fk_col,
        Operator::Eq,
        QailValue::String(parent_id.clone()),
    );
    let mut strip_tenant_scope_column = false;

    // Column selection
    if let Some(ref select) = params.select {
        let mut cols =
            crate::rest::filters::parse_select_columns(select).map_err(ApiError::parse_error)?;
        if let Some(scope_column) = tenant_scope_column
            && !cols.iter().any(|col| col == "*")
            && !cols.iter().any(|col| col == scope_column)
        {
            cols.push(scope_column.to_string());
            strip_tenant_scope_column = true;
        }
        if !cols.is_empty() {
            cmd = cmd.columns(cols);
        }
    }

    // Sorting (multi-column)
    if let Some(ref sort) = params.sort {
        cmd = apply_sorting(cmd, sort).map_err(ApiError::parse_error)?;
