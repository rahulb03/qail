use super::*;

/// Fast query execution — uses fetch_all_fast (AST-native wire).
/// Returns array-of-arrays without column names.
pub(super) async fn execute_qail_cmd_fast(
    state: &Arc<GatewayState>,
    auth: &crate::auth::AuthContext,
    mut cmd: qail_core::ast::Qail,
    tenant_guard_plan: Option<&crate::tenant_guard::TenantGuardPlan>,
    extensions: &axum::http::Extensions,
) -> Result<Json<FastQueryResponse>, ApiError> {
    state.optimize_qail_for_execution(&mut cmd);
    crate::access::check_access_policy(state.as_ref(), auth, &cmd)?;
    let is_read_only = command_is_read_only_for_release(&cmd);

    let (depth, filters, joins) = query_complexity(&cmd);
    if let Err(api_err) = state.complexity_guard.check(depth, filters, joins) {
        crate::metrics::record_complexity_rejected();
        return Err(api_err);
    }

    if matches!(
        cmd.action,
        Action::Search
            | Action::Upsert
            | Action::Scroll
            | Action::CreateCollection
            | Action::DeleteCollection
    ) {
        return Err(ApiError::bad_request(
            "UNSUPPORTED_ACTION",
            "Vector operations not supported on /qail/fast",
        ));
    }

    let mut conn = state
        .acquire_with_auth_rls_guarded(auth, Some(&cmd.table))
        .await?;

    let timer = crate::metrics::QueryTimer::new(&cmd.table, &cmd.action.to_string());
    let rows = if tenant_guard_plan.is_some_and(|plan| plan.verify_rows) {
        // Tenant boundary verification needs column metadata so it can locate
        // the tenant column before returning positional arrays.
        conn.fetch_all_uncached(&cmd).await
    } else {
        conn.fetch_all_fast(&cmd).await
    }
    .map_err(|e| ApiError::from_pg_driver_error(&e, Some(&cmd.table)));
    let duration_ms = timer.elapsed_ms();
    timer.finish(rows.is_ok());
    let rows = match rows {
        Ok(rows) => rows,
        Err(err) => {
            conn.release().await;
            return Err(err);
        }
    };

    if let (Some(tenant_id), Some(plan)) = (auth.tenant_id.as_deref(), tenant_guard_plan)
        && plan.verify_rows
    {
        let guard_rows: Vec<serde_json::Value> = rows.iter().map(row_to_json).collect();
        if let Err(v) = crate::tenant_guard::verify_tenant_boundary(
            &guard_rows,
            tenant_id,
            &plan.column,
            &cmd.table,
            "qail_cmd_fast",
        ) {
            tracing::error!("{}", v);
            if is_read_only {
                conn.release().await;
            } else {
                let _ = conn.rollback_and_release().await;
            }
            return Err(ApiError::with_code(
                "TENANT_BOUNDARY_VIOLATION",
                "Data integrity error",
            ));
        }
    }

    let strip_index = tenant_guard_plan
        .filter(|plan| plan.strip_output_column)
        .and_then(|plan| {
            rows.first()
                .and_then(|row| crate::tenant_guard::tenant_column_index(row, &plan.column))
        });
    let json_rows: Vec<Vec<serde_json::Value>> = rows
        .iter()
        .map(|row| {
            let mut values = row_to_array(row);
            if let Some(idx) = strip_index
                && idx < values.len()
            {
                values.remove(idx);
            }
            values
        })
        .collect();

    if is_read_only {
        conn.release().await;
    } else {
        conn.release_checked()
            .await
            .map_err(|e| ApiError::from_pg_driver_error(&e, Some(&cmd.table)))?;
    }

    let count = json_rows.len();
    let request_id = match extensions.get::<crate::middleware::RequestId>() {
        Some(id) => id.0.clone(),
        None => String::new(),
    };

    Ok(Json(FastQueryResponse {
        rows: json_rows,
        count,
        metadata: Some(crate::handler::ResponseMetadata {
            request_id,
            duration_ms: Some(duration_ms),
            next_page_offset: None,
        }),
    }))
}

/// Extract query complexity metrics from a QAIL AST.
///
/// Returns (depth, filter_count, join_count) where:
/// - depth = CTEs + set ops + source subquery nesting
/// - filter_count = total conditions across all Filter cages
/// - join_count = number of JOIN clauses
pub(super) async fn execute_qail_cmd(
    state: &Arc<GatewayState>,
    auth: &crate::auth::AuthContext,
    mut cmd: qail_core::ast::Qail,
    tenant_guard_plan: Option<&crate::tenant_guard::TenantGuardPlan>,
    extensions: &axum::http::Extensions,
) -> Result<Json<QueryResponse>, ApiError> {
    state.optimize_qail_for_execution(&mut cmd);
    crate::access::check_access_policy(state.as_ref(), auth, &cmd)?;

    let (depth, filters, joins) = query_complexity(&cmd);
    if let Err(api_err) = state.complexity_guard.check(depth, filters, joins) {
        tracing::warn!(
            table = %cmd.table,
            depth, filters, joins,
            "Query rejected by complexity guard"
        );
        crate::metrics::record_complexity_rejected();
        return Err(api_err);
    }

    if matches!(
        cmd.action,
        Action::Search
            | Action::Upsert
            | Action::Scroll
            | Action::CreateCollection
            | Action::DeleteCollection
    ) {
        #[cfg(feature = "qdrant")]
        {
            return execute_qdrant_cmd(state, auth, cmd).await;
        }
        #[cfg(not(feature = "qdrant"))]
        {
            return Err(ApiError::bad_request(
                "QDRANT_DISABLED",
                "Vector operations require the 'qdrant' feature",
            ));
        }
    }

    let table = qail_table_name(&cmd.table);
    let is_read_only = command_is_read_only_for_release(&cmd);
    let should_cache_query = command_is_cacheable_query(&cmd);

    let cache_key = auth_scoped_cache_key(auth, &cmd);

    if should_cache_query && let Some(cached) = state.cache.get(&cache_key) {
        tracing::debug!("Cache HIT for table '{}'", table);
        if let Ok(mut response) = serde_json::from_str::<QueryResponse>(&cached) {
            let request_id = match extensions.get::<crate::middleware::RequestId>() {
                Some(id) => id.0.clone(),
                None => String::new(),
            };
            response.metadata = Some(crate::handler::ResponseMetadata {
                request_id,
                duration_ms: None, // Cached
                next_page_offset: None,
            });
            return Ok(Json(response));
        }
    }

    let mut conn = state
        .acquire_raw_with_auth_guarded(auth, Some(&cmd.table))
        .await?;

    let rls_sql = qail_pg::rls_sql_with_timeouts(
        &auth.to_rls_context(),
        state.config.statement_timeout_ms,
        state.config.lock_timeout_ms,
    );

    let timer = crate::metrics::QueryTimer::new(&cmd.table, &cmd.action.to_string());
    let rows = conn
        .fetch_all_with_rls(&cmd, &rls_sql)
        .await
        .map_err(|e| ApiError::from_pg_driver_error(&e, Some(&cmd.table)));
    let duration_ms = timer.elapsed_ms();
    timer.finish(rows.is_ok());
    let rows = match rows {
        Ok(rows) => rows,
        Err(err) => {
            conn.release().await;
            return Err(err);
        }
    };

    let mut json_rows: Vec<serde_json::Value> = rows.iter().map(row_to_json).collect();

    let _proof = if let (Some(tenant_id), Some(plan)) =
        (auth.tenant_id.as_deref(), tenant_guard_plan)
        && plan.verify_rows
    {
        match crate::tenant_guard::verify_tenant_boundary(
            &json_rows,
            tenant_id,
            &plan.column,
            &table,
            "qail_cmd",
        ) {
            Ok(proof) => proof,
            Err(v) => {
                tracing::error!("{}", v);
                if is_read_only {
                    conn.release().await;
                } else {
                    let _ = conn.rollback_and_release().await;
                }
                return Err(ApiError::with_code(
                    "TENANT_BOUNDARY_VIOLATION",
                    "Data integrity error",
                ));
            }
        }
    } else {
        crate::tenant_guard::TenantVerified::unscoped()
    };

    if let Some(plan) = tenant_guard_plan
        && plan.strip_output_column
    {
        crate::tenant_guard::strip_tenant_column_from_json_rows(&mut json_rows, &plan.column);
    }

    let count = json_rows.len();
    let request_id = match extensions.get::<crate::middleware::RequestId>() {
        Some(id) => id.0.clone(),
        None => String::new(),
    };

    let response = QueryResponse {
        rows: json_rows,
        count,
        metadata: Some(crate::handler::ResponseMetadata {
            request_id,
            duration_ms: Some(duration_ms),
            next_page_offset: None,
        }),
    };

    if is_read_only {
        conn.release().await;
    } else {
        conn.release_checked()
            .await
            .map_err(|e| ApiError::from_pg_driver_error(&e, Some(&cmd.table)))?;
    }

    if should_cache_query {
        if let Ok(json) = serde_json::to_string(&response) {
            let cache_tables = cache_tables_for_qail(&cmd);
            let cache_table_refs: Vec<&str> = cache_tables.iter().map(String::as_str).collect();
            state
                .cache
                .set_for_tables(&cache_key, &cache_table_refs, json);
            tracing::debug!("Cache STORE for table '{}' ({} rows)", table, count);
        }
