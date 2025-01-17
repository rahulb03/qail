//! EXPLAIN endpoint for query plan analysis.

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::Json,
};
use qail_core::ast::{JoinKind, Operator, Value as QailValue};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::GatewayState;
use crate::auth::authenticate_request;
use crate::middleware::ApiError;

use super::extract_table_name;
use super::filters::{
    apply_sorting, parse_cursor_value, parse_expand_relations, parse_filters_checked,
};
use super::handlers::{check_table_not_blocked, primary_sort_for_cursor};
use super::types::ListParams;

fn apply_cursor_filter(
    mut cmd: qail_core::ast::Qail,
    cursor: Option<&str>,
    sort: Option<&str>,
    default_sort_column: &str,
) -> Result<qail_core::ast::Qail, ApiError> {
    let Some(cursor) = cursor else {
        return Ok(cmd);
    };

    let (sort_col, sort_desc) = primary_sort_for_cursor(sort, default_sort_column);
    let cursor_val = parse_cursor_value(cursor).map_err(ApiError::parse_error)?;
    if sort_desc {
        cmd = cmd.lt(&sort_col, cursor_val);
    } else {
        cmd = cmd.gt(&sort_col, cursor_val);
    }
    Ok(cmd)
}

fn parse_explain_plan_rows(raw_rows: &[Vec<Option<Vec<u8>>>]) -> Result<Vec<Value>, ApiError> {
    let mut plan = Vec::with_capacity(raw_rows.len());
    for (idx, cols) in raw_rows.iter().enumerate() {
        let bytes = cols
            .first()
            .and_then(|c| c.as_ref())
            .ok_or_else(|| ApiError::internal(format!("EXPLAIN row {idx} is missing plan JSON")))?;
        let raw = std::str::from_utf8(bytes).map_err(|e| {
            ApiError::internal(format!("EXPLAIN row {idx} contains invalid UTF-8: {e}"))
        })?;
        let value = serde_json::from_str(raw).map_err(|e| {
            ApiError::internal(format!("EXPLAIN row {idx} contains invalid JSON: {e}"))
        })?;
        plan.push(value);
    }
    Ok(plan)
}

/// GET /api/{table}/_explain — return EXPLAIN ANALYZE for the query
///
/// Accepts the same query params as the list handler (filters, sort, expand, etc.)
/// and returns the PostgreSQL execution plan as JSON.
pub(crate) async fn explain_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(params): Query<ListParams>,
    request: axum::extract::Request,
) -> Result<Json<Value>, ApiError> {
    let table_name =
        extract_table_name(request.uri()).ok_or_else(|| ApiError::not_found("table"))?;
    check_table_not_blocked(&state, &table_name)?;

    let table = state
        .schema
        .table(&table_name)
        .ok_or_else(|| ApiError::not_found(&table_name))?;

    let auth = authenticate_request(state.as_ref(), &headers).await?;

    // SECURITY: Restrict EXPLAIN ANALYZE to admin roles only.
    // This endpoint executes the query and reveals plan internals (costs, indexes, row counts).
    if !auth.can_run_explain_analyze() {
        return Err(ApiError::forbidden(
            "EXPLAIN ANALYZE requires platform administrator access",
        ));
    }

    // Build query (same as list_handler)
    let (limit, offset) = params
        .bounded_limit_offset(state.config.max_result_rows)
        .map_err(ApiError::parse_error)?;
    let mut cmd = qail_core::ast::Qail::get(&table_name);

    // Apply select
    if let Some(ref select) = params.select {
        let cols =
            crate::rest::filters::parse_select_columns(select).map_err(ApiError::parse_error)?;
        if !cols.is_empty() {
            cmd = cmd.columns(cols);
        }
    }

    let default_sort_column = table.primary_key.as_deref().unwrap_or("id");

    // Apply sorting — default to the schema primary key for deterministic pagination
    if let Some(ref sort) = params.sort {
        cmd = apply_sorting(cmd, sort).map_err(ApiError::parse_error)?;
    } else if crate::rest::filters::is_safe_identifier(default_sort_column) {
        cmd = cmd.order_asc(default_sort_column);
    }

    // Apply expand (flat JOIN only) — enforce depth limit
    let mut has_joins = false;
    if let Some(ref expand) = params.expand {
        let (relations, nested_relations) =
            parse_expand_relations(expand, state.config.max_expand_depth)
                .map_err(ApiError::parse_error)?;
        if !nested_relations.is_empty() {
            return Err(ApiError::parse_error(format!(
                "Nested expand is not supported by _explain: {}",
                nested_relations.join(",")
            )));
        }
        for rel in relations {
            check_table_not_blocked(&state, rel)?;
            if let Some((fk_col, ref_col)) = state.schema.relation_for(&table_name, rel) {
                let left = format!("{}.{}", table_name, fk_col);
                let right = format!("{}.{}", rel, ref_col);
                cmd = cmd.join(JoinKind::Left, rel, &left, &right);
                has_joins = true;
            } else if state.schema.relation_for(rel, &table_name).is_some() {
                return Err(ApiError::parse_error(format!(
                    "Reverse relation '{}' expands one-to-many and can duplicate parent rows. Use 'nested:{}' instead.",
                    rel, rel
                )));
            }
        }
    }

    // When JOINs are present, table-qualify base table columns
    if has_joins {
        use qail_core::ast::Expr;
        if cmd.columns.is_empty() || cmd.columns == vec![Expr::Named("*".into())] {
            cmd.columns = vec![Expr::Named(format!("{}.*", table_name))];
        } else {
            cmd.columns = cmd
                .columns
                .into_iter()
                .map(|expr| match expr {
                    Expr::Named(ref name) if !name.contains('.') => {
                        Expr::Named(format!("{}.{}", table_name, name))
                    }
                    other => other,
                })
                .collect();
        }
    }

