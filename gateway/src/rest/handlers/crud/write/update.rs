use super::*;

fn reject_tenant_column_update(
    obj: &serde_json::Map<String, Value>,
    tenant_column: &str,
    tenant_id: Option<&str>,
) -> Result<(), ApiError> {
    if tenant_id.is_some()
        && obj
            .keys()
            .any(|key| identifier_matches_column(key, tenant_column))
    {
        return Err(ApiError::forbidden(format!(
            "Field '{}' is server-managed and cannot be updated",
            tenant_column
        )));
    }
    Ok(())
}

fn reject_primary_key_update(
    obj: &serde_json::Map<String, Value>,
    primary_key: &str,
) -> Result<(), ApiError> {
    if obj
        .keys()
        .any(|key| identifier_matches_column(key, primary_key))
    {
        return Err(ApiError::bad_request(
            "VALIDATION_ERROR",
            format!(
                "Field '{}' is path-managed and cannot be updated",
                primary_key
            ),
        ));
    }
    Ok(())
}

fn build_branch_update_overlay_row(
    base_row: Option<Value>,
    obj: serde_json::Map<String, Value>,
    pk_column: &str,
    row_id: &str,
    tenant_column: &str,
    tenant_id: Option<&str>,
) -> Result<Value, ApiError> {
    let mut overlay_obj = match base_row {
        Some(Value::Object(obj)) => obj,
        Some(_) => {
            return Err(ApiError::internal(
                "Branch update base row must be a JSON object",
            ));
        }
        None => serde_json::Map::new(),
    };
    for (key, value) in obj {
        overlay_obj.insert(key, value);
    }
    overlay_obj.insert(pk_column.to_string(), Value::String(row_id.to_string()));
    if let Some(tid) = tenant_id {
        overlay_obj.insert(tenant_column.to_string(), Value::String(tid.to_string()));
    }
    Ok(Value::Object(overlay_obj))
}

pub(crate) async fn update_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(mutation_params): Query<MutationParams>,
    request: axum::extract::Request,
) -> Result<Json<SingleResponse>, ApiError> {
    let table_name =
        extract_table_name(request.uri()).ok_or_else(|| ApiError::not_found("table"))?;
    check_table_not_blocked(&state, &table_name)?;

    // F5: Accept any PK type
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
        .ok_or_else(|| ApiError::internal("Table has no primary key"))?
        .clone();

    let auth = authenticate_request(state.as_ref(), &headers).await?;
    let tenant_scope =
        crate::rest::tenant_scope_filter_for_table(state.as_ref(), &auth, &table_name);
    let tenant_scope_column = tenant_scope.as_ref().map(|(column, _)| column.clone());

    // Parse JSON body
    let body = axum::body::to_bytes(request.into_body(), state.config.max_request_body_bytes)
        .await
        .map_err(|e| ApiError::parse_error(e.to_string()))?;
    let body: Value =
        crate::json_input::decode_value(&body, crate::json_input::JsonInputLimits::default())
            .map_err(|e| ApiError::parse_error(e.to_string()))?;
