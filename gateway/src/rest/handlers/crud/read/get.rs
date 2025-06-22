use super::*;

fn apply_branch_single_row_constraints(
    row: &mut Value,
    policy_filter_cages: &[qail_core::ast::Cage],
    selected_columns: Option<&[String]>,
) -> Result<bool, ApiError> {
    if !super::list::row_matches_policy_filter_cages(row, policy_filter_cages)? {
        return Ok(false);
    }

    if let Some(selected_columns) = selected_columns {
        project_rows_to_selected_columns(std::slice::from_mut(row), selected_columns);
    }

    Ok(true)
}

pub(crate) async fn get_by_id_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: axum::extract::Request,
) -> Result<Json<SingleResponse>, ApiError> {
    let table_name =
        extract_table_name(request.uri()).ok_or_else(|| ApiError::not_found("table"))?;
    check_table_not_blocked(&state, &table_name)?;

    // F5: Accept any PK type (UUID, text, integer, serial, etc.)
    // Let Postgres validate the value against the actual column type.
    if id.is_empty() {
        return Err(ApiError::parse_error(
            "ID parameter cannot be empty".to_string(),
        ));
    }

    let table = state
        .schema
        .table(&table_name)
        .ok_or_else(|| ApiError::not_found(&table_name))?;

    let pk = table
        .primary_key
        .as_ref()
        .ok_or_else(|| ApiError::internal("Table has no primary key"))?;

    let auth = authenticate_request(state.as_ref(), &headers).await?;
    let tenant_scope =
        crate::rest::tenant_scope_filter_for_table(state.as_ref(), &auth, &table_name);
    let branch_ctx = extract_branch_from_headers(&headers)?;
    if branch_ctx.branch_name().is_some() && !auth.can_use_branching() {
        return Err(ApiError::forbidden(
            "Platform administrator role required for branch overlay reads",
        ));
    }

    // Build: get table[pk = $id] — use String value; PG handles type coercion
    let mut cmd = qail_core::ast::Qail::get(&table_name)
        .filter(pk, Operator::Eq, QailValue::String(id.clone()))
        .limit(1);
    if let Some((scope_column, tenant_id)) = tenant_scope.as_ref() {
        cmd = cmd.filter(
            scope_column,
            Operator::Eq,
            QailValue::String(tenant_id.clone()),
        );
    }

    let branch_policy_filter_start = cmd.cages.len();

    // Apply RLS
    state
        .policy_engine
        .apply_policies(&auth, &mut cmd)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;

    let branch_policy_filter_cages = if branch_ctx.branch_name().is_some() {
        super::list::branch_policy_filter_cages_from(&cmd, branch_policy_filter_start)
    } else {
        Vec::new()
    };
    let mut strip_tenant_scope_column = false;
    if let Some((scope_column, _)) = tenant_scope.as_ref() {
        strip_tenant_scope_column =
            crate::tenant_guard::ensure_tenant_column_projected(&mut cmd, scope_column)
                .map_err(|e| ApiError::bad_request("TENANT_GUARD_PROJECTION", e.to_string()))?;
    }
    let branch_projection = if branch_ctx.branch_name().is_some() {
        super::list::branch_projection_columns_from_cmd(&cmd)?
    } else {
        None
    };
    if branch_ctx.branch_name().is_some() {
        super::list::ensure_branch_policy_filter_columns_projected(
            &mut cmd,
            &branch_policy_filter_cages,
        )?;
    }

    state.optimize_qail_for_execution(&mut cmd);
    crate::access::check_access_policy(state.as_ref(), &auth, &cmd)?;

    // Execute
    let mut conn = state
        .acquire_with_auth_rls_guarded(&auth, Some(&table_name))
        .await?;

    let rows = match conn.fetch_all_uncached(&cmd).await {
        Ok(rows) => rows,
        Err(e) => {
            conn.release().await;
            return Err(ApiError::from_pg_driver_error(&e, Some(&table_name)));
        }
    };

    let mut data = rows.first().map(row_to_json);
