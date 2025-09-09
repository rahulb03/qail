use super::common::parse_cached_query;
use super::*;

fn build_export_tenant_violation_check(
    cmd: &qail_core::ast::Qail,
    tenant_column: &str,
    tenant_id: &str,
) -> qail_core::ast::Qail {
    use qail_core::ast::{
        AggregateFunc, CageKind, Expr, GroupByMode, Operator, Value as QailValue,
    };

    let mut guard_cmd = cmd.clone();
    guard_cmd.action = Action::Get;
    guard_cmd.columns = vec![Expr::Aggregate {
        col: "*".to_string(),
        func: AggregateFunc::Count,
        distinct: false,
        filter: None,
        alias: Some("violation_count".to_string()),
        args: Vec::new(),
        order_by: Vec::new(),
        within_group: Vec::new(),
    }];
    guard_cmd.distinct = false;
    guard_cmd.distinct_on.clear();
    guard_cmd.having.clear();
    // Only the first row is read: ROLLUP/CUBE/GROUPING SETS would split the
    // count into groups and hide violations outside the first one.
    guard_cmd.group_by_mode = GroupByMode::Simple;
    guard_cmd.set_ops.clear();
    guard_cmd.fetch = None;
    guard_cmd
        .cages
        .retain(|cage| matches!(cage.kind, CageKind::Filter));

    let filter_column = if guard_cmd.joins.is_empty() {
        tenant_column.to_string()
    } else {
        format!("{}.{}", guard_cmd.table, tenant_column)
    };
    guard_cmd.filter(
        filter_column,
        Operator::Ne,
        QailValue::String(tenant_id.to_string()),
    )
}

fn export_violation_count(row: &serde_json::Value) -> Result<u64, &'static str> {
    row.get("violation_count")
        .and_then(|value| match value {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(s) => s.parse::<u64>().ok(),
            _ => None,
        })
        .ok_or("export tenant guard returned a missing or invalid violation_count")
}

pub async fn execute_query(
    State(state): State<Arc<GatewayState>>,
    extensions: axum::http::Extensions,
    request: axum::extract::Request,
) -> Result<Json<QueryResponse>, ApiError> {
    let (parts, body) = request.into_parts();
    let auth = authenticate_request(state.as_ref(), &parts.headers).await?;
    let body = axum::body::to_bytes(body, state.config.max_request_body_bytes)
        .await
        .map_err(|e| ApiError::parse_error(e.to_string()))?;
    let query_text = std::str::from_utf8(&body)
        .map_err(|e| ApiError::parse_error(format!("Request body is not valid UTF-8: {}", e)))?
        .trim();

    if query_text.is_empty() {
        return Err(ApiError::bad_request("EMPTY_QUERY", "Empty query"));
    }

    tracing::debug!(
        "Executing text query: {} (user: {})",
        query_text,
        auth.user_id
    );

    let mut cmd = parse_cached_query(&state, query_text)?;

    reject_dangerous_action(&cmd)?;
    let tenant_guard_plan =
        crate::tenant_guard::prepare_tenant_guarded_query(state.as_ref(), &auth, &mut cmd)
            .map_err(|e| ApiError::bad_request("TENANT_GUARD_PROJECTION", e.to_string()))?;

    if !is_query_allowed(&state.allow_list, &cmd) {
        tracing::warn!("Query rejected by allow-list: {}", query_text);
        return Err(ApiError::with_code(
            "QUERY_NOT_ALLOWED",
            "Query not in allow-list",
        ));
    }

    if let Err(e) = state.policy_engine.apply_policies(&auth, &mut cmd) {
        tracing::warn!("Policy error: {}", e);
        return Err(ApiError::with_code("POLICY_DENIED", e.to_string()));
    }
    if let Some(ref plan) = tenant_guard_plan
        && plan.verify_rows
    {
        crate::tenant_guard::ensure_verifiable_tenant_projection(&cmd, &plan.column)
            .map_err(|e| ApiError::forbidden(e.to_string()))?;
    }

    clamp_query_limit(&mut cmd, state.config.max_result_rows);
    execute_qail_cmd(&state, &auth, cmd, tenant_guard_plan.as_ref(), &extensions).await
}

/// Execute a streaming export query (POST /qail/export).
///
/// Accepts QAIL text that must compile to `Action::Export` and streams raw
/// COPY TO STDOUT chunks to the HTTP response body.
pub async fn execute_query_export(
    State(state): State<Arc<GatewayState>>,
    request: axum::extract::Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    let auth = authenticate_request(state.as_ref(), &parts.headers).await?;
    let body = axum::body::to_bytes(body, state.config.max_request_body_bytes)
        .await
        .map_err(|e| ApiError::parse_error(e.to_string()))?;
    let query_text = std::str::from_utf8(&body)
        .map_err(|e| ApiError::parse_error(format!("Request body is not valid UTF-8: {}", e)))?
        .trim();
    if query_text.is_empty() {
        return Err(ApiError::bad_request("EMPTY_QUERY", "Empty query"));
    }

    let mut cmd = parse_cached_query(&state, query_text)?;

    if cmd.action != Action::Export {
        return Err(ApiError::bad_request(
            "EXPORT_ONLY",
            "Endpoint /qail/export only accepts QAIL export commands",
        ));
    }

    reject_dangerous_action(&cmd)?;

    // The export path re-checks the tenant boundary below; only the rewrite is used here.
    crate::tenant_guard::prepare_tenant_guarded_query(state.as_ref(), &auth, &mut cmd)
        .map_err(|e| ApiError::bad_request("TENANT_GUARD_PROJECTION", e.to_string()))?;

    if !is_query_allowed(&state.allow_list, &cmd) {
        tracing::warn!("Export query rejected by allow-list: {}", query_text);
        return Err(ApiError::with_code(
            "QUERY_NOT_ALLOWED",
            "Query not in allow-list",
        ));
    }

    if let Err(e) = state.policy_engine.apply_policies(&auth, &mut cmd) {
        tracing::warn!("Policy error: {}", e);
        return Err(ApiError::with_code("POLICY_DENIED", e.to_string()));
    }

