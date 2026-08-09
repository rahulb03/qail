use super::*;

fn normalize_create_object_for_tenant(
    mut obj: serde_json::Map<String, Value>,
    tenant_column: &str,
    tenant_id: Option<&str>,
) -> Result<serde_json::Map<String, Value>, ApiError> {
    let Some(tid) = tenant_id else {
        return Ok(obj);
    };

    let tenant_value = Value::String(tid.to_string());
    let mut tenant_keys = Vec::new();
    for (key, existing) in &obj {
        if !identifier_matches_column(key, tenant_column) {
            continue;
        }
        if existing != &tenant_value {
            return Err(ApiError::forbidden(format!(
                "Field '{}' must match authenticated tenant context",
                tenant_column
            )));
        }
        tenant_keys.push(key.clone());
    }

    for key in tenant_keys {
        obj.remove(&key);
    }
    obj.insert(tenant_column.to_string(), tenant_value);
    Ok(obj)
}

fn pk_to_overlay_key(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn create_request_can_skip_required_validation(
    prefer_wants_upsert: bool,
    prefer_wants_ignore_duplicates: bool,
    has_explicit_on_conflict: bool,
) -> bool {
    prefer_wants_upsert || prefer_wants_ignore_duplicates || has_explicit_on_conflict
}

fn validate_create_batch_size(item_count: usize, max_batch_queries: usize) -> Result<(), ApiError> {
    if item_count > max_batch_queries {
        return Err(ApiError::parse_error(format!(
            "Batch create item count {} exceeds maximum {}",
            item_count, max_batch_queries
        )));
    }
    Ok(())
}

fn resolve_prefer_conflict_column(
    prefer_wants_upsert: bool,
    prefer_wants_ignore_duplicates: bool,
    has_explicit_on_conflict: bool,
    primary_key: Option<&str>,
) -> Result<Option<String>, ApiError> {
    if has_explicit_on_conflict || (!prefer_wants_upsert && !prefer_wants_ignore_duplicates) {
        return Ok(None);
    }

    primary_key
        .filter(|pk| !pk.trim().is_empty())
        .map(|pk| Some(pk.to_string()))
        .ok_or_else(|| {
            ApiError::bad_request(
                "VALIDATION_ERROR",
                "Prefer resolution requires a primary key or explicit on_conflict parameter",
            )
        })
}

fn branch_insert_overlay_key(
    obj: &serde_json::Map<String, Value>,
    pk_col: &str,
) -> Result<String, ApiError> {
    let value = obj.get(pk_col).ok_or_else(|| {
        ApiError::bad_request(
            "VALIDATION_ERROR",
            format!(
                "Branch insert requires primary key column '{}' in payload",
                pk_col
            ),
        )
    })?;

    pk_to_overlay_key(value).ok_or_else(|| {
        ApiError::bad_request(
            "VALIDATION_ERROR",
            format!(
                "Branch insert primary key column '{}' must be a non-null scalar value",
                pk_col
            ),
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpsertConflictMode {
    ExplicitUpdate,
    ImplicitMerge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnConflictActionParam {
    Update,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZeroRowConflictDisposition {
    RejectAsConflict,
    AcceptAsNoop,
}

fn upsert_update_assignments<'a>(
    obj: &'a serde_json::Map<String, Value>,
    conflict_cols: &[&str],
    enforce_tenant_column: bool,
    tenant_column: &str,
) -> Vec<(&'a str, Expr)> {
    obj.keys()
        .filter(|k| {
            !conflict_cols
                .iter()
                .any(|conflict_col| identifier_matches_column(k, conflict_col))
        })
        .filter(|k| !enforce_tenant_column || !identifier_matches_column(k, tenant_column))
        .filter(|k| crate::rest::filters::is_safe_identifier(k))
        .map(|k| (k.as_str(), Expr::Named(format!("EXCLUDED.{}", k))))
        .collect()
}

fn object_value_for_column<'a>(
    obj: &'a serde_json::Map<String, Value>,
    column: &str,
) -> Option<&'a Value> {
    obj.iter()
        .find(|(key, _)| identifier_matches_column(key, column))
        .map(|(_, value)| value)
}

fn parse_explicit_on_conflict_columns(input: &str) -> Result<Vec<String>, ApiError> {
    crate::rest::filters::parse_identifier_csv(input).map_err(|msg| {
        ApiError::bad_request(
            "VALIDATION_ERROR",
            format!("Invalid on_conflict parameter: {}", msg),
        )
    })
}

fn parse_explicit_on_conflict_param(input: Option<&str>) -> Result<Option<Vec<String>>, ApiError> {
    input.map(parse_explicit_on_conflict_columns).transpose()
}

fn parse_on_conflict_action(input: Option<&str>) -> Result<OnConflictActionParam, ApiError> {
    let Some(input) = input else {
        return Ok(OnConflictActionParam::Update);
    };

    match input.trim().to_ascii_lowercase().as_str() {
        "update" => Ok(OnConflictActionParam::Update),
        "nothing" => Ok(OnConflictActionParam::Nothing),
        _ => Err(ApiError::bad_request(
            "VALIDATION_ERROR",
            "Invalid on_conflict_action parameter: expected 'update' or 'nothing'",
        )),
    }
}

fn apply_on_conflict_update_or_noop(
    cmd: qail_core::ast::Qail,
    conflict_cols: &[&str],
    updates: &[(&str, Expr)],
    mode: UpsertConflictMode,
) -> Result<qail_core::ast::Qail, ApiError> {
    if updates.is_empty() {
        return match mode {
            UpsertConflictMode::ImplicitMerge => Ok(cmd.on_conflict_nothing(conflict_cols)),
            UpsertConflictMode::ExplicitUpdate => Err(ApiError::bad_request(
                "VALIDATION_ERROR",
                "on_conflict update requires at least one non-conflict updatable column",
            )),
        };
    }

    Ok(cmd.on_conflict_update(conflict_cols, updates))
}

fn guard_upsert_conflict_update_tenant(
    cmd: qail_core::ast::Qail,
    tenant_scope: Option<(&str, &str)>,
) -> qail_core::ast::Qail {
    let Some((scope_column, tenant_id)) = tenant_scope else {
        return cmd;
    };
    let has_conflict_update = cmd.on_conflict.as_ref().is_some_and(|on_conflict| {
        matches!(
            on_conflict.action,
            qail_core::ast::ConflictAction::DoUpdate { .. }
        )
    });
    if !has_conflict_update {
        return cmd;
    }

    cmd.filter(
        scope_column,
        Operator::Eq,
        QailValue::String(tenant_id.to_string()),
    )
}

fn zero_row_conflict_disposition(cmd: &qail_core::ast::Qail) -> Option<ZeroRowConflictDisposition> {
    match cmd
        .on_conflict
        .as_ref()
        .map(|on_conflict| &on_conflict.action)
    {
        Some(qail_core::ast::ConflictAction::DoUpdate { .. }) => {
            Some(ZeroRowConflictDisposition::RejectAsConflict)
        }
        Some(qail_core::ast::ConflictAction::DoNothing) => {
            Some(ZeroRowConflictDisposition::AcceptAsNoop)
        }
        None => None,
    }
}

fn apply_create_probe_returning(
    cmd: qail_core::ast::Qail,
    table: &crate::schema::GatewayTable,
) -> qail_core::ast::Qail {
    if let Some(column) = table
        .primary_key
        .as_deref()
        .or_else(|| table.columns.first().map(|column| column.name.as_str()))
        .filter(|column| crate::rest::filters::is_safe_identifier(column))
    {
        cmd.returning([column])
    } else {
        cmd.returning_all()
    }
}

fn build_upsert_old_row_lookup(
    table_name: &str,
    conflict_cols: &[String],
    obj: &serde_json::Map<String, Value>,
    tenant_scope: Option<(&str, &str)>,
) -> Result<qail_core::ast::Qail, ApiError> {
    if conflict_cols.is_empty() {
        return Err(ApiError::bad_request(
            "VALIDATION_ERROR",
            "on_conflict update requires at least one conflict column for event classification",
        ));
    }

    let mut cmd = qail_core::ast::Qail::get(table_name).limit(1);
    for column in conflict_cols {
        let value = object_value_for_column(obj, column).ok_or_else(|| {
            ApiError::bad_request(
                "VALIDATION_ERROR",
                format!(
                    "on_conflict update with triggers requires conflict column '{}' in payload",
                    column
                ),
            )
        })?;
        cmd = cmd.filter(column, Operator::Eq, json_to_qail_value(value));
    }

    if let Some((scope_column, tenant_id)) = tenant_scope {
        cmd = cmd.filter(
            scope_column,
            Operator::Eq,
            QailValue::String(tenant_id.to_string()),
        );
    }

    Ok(cmd)
}

pub(crate) async fn create_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(mutation_params): Query<MutationParams>,
    request: axum::extract::Request,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let table_name =
        extract_table_name(request.uri()).ok_or_else(|| ApiError::not_found("table"))?;
    check_table_not_blocked(&state, &table_name)?;

    let table = state
        .schema
        .table(&table_name)
        .ok_or_else(|| ApiError::not_found(&table_name))?;

    let auth = authenticate_request(state.as_ref(), &headers).await?;
    let tenant_scope =
        crate::rest::tenant_scope_filter_for_table(state.as_ref(), &auth, &table_name);
    let tenant_scope_column = tenant_scope.as_ref().map(|(column, _)| column.clone());
    let prefer = parse_prefer_header(&headers);

    // Validate required columns upfront (skip for upserts — conflict rows may exist)
    let required: Vec<String> = if create_request_can_skip_required_validation(
        prefer.wants_upsert(),
        prefer.wants_ignore_duplicates(),
        mutation_params.on_conflict.is_some(),
    ) {
        Vec::new() // Upsert: required columns may already exist in the row
    } else {
        table
            .required_columns()
            .iter()
            .map(|c| c.name.clone())
            // Skip tenant_column from required validation — it will be auto-injected
            // from the auth context if not provided by the client.
            .filter(|name| {
                !(auth.tenant_id.is_some()
                    && tenant_scope_column
                        .as_ref()
                        .is_some_and(|scope_column| name == scope_column))
            })
            .collect()
    };

    // Parse JSON body
    let body = axum::body::to_bytes(request.into_body(), state.config.max_request_body_bytes)
        .await
        .map_err(|e| ApiError::parse_error(e.to_string()))?;
    let body: Value =
        crate::json_input::decode_value(&body, crate::json_input::JsonInputLimits::default())
            .map_err(|e| ApiError::parse_error(e.to_string()))?;

    // Detect batch vs single.
    let (is_batch, objects): (bool, Vec<serde_json::Map<String, Value>>) = match body {
        Value::Array(values) => {
            let objects = values
                .into_iter()
                .map(|value| match value {
                    Value::Object(obj) => Ok(obj),
                    _ => Err(ApiError::parse_error("Batch items must be JSON objects")),
                })
                .collect::<Result<Vec<_>, _>>()?;
            (true, objects)
        }
        Value::Object(obj) => (false, vec![obj]),
        _ => return Err(ApiError::parse_error("Expected JSON object or array")),
    };

    if objects.is_empty() {
        return Err(ApiError::parse_error("Empty request body"));
    }
    if is_batch {
        validate_create_batch_size(objects.len(), state.config.max_batch_queries)?;
    }

    // Validate required columns for each object
    for (i, obj) in objects.iter().enumerate() {
        for col_name in &required {
            if !obj.contains_key(col_name) {
                return Err(ApiError::parse_error(format!(
                    "Missing required field '{}' in item {}",
                    col_name, i
                )));
            }
        }
    }
    // SECURITY: Fail closed on invalid JSON keys instead of silently skipping.
    // Skipping can produce unintended default-row inserts.
    for obj in &objects {
        super::validate_mutation_payload_keys(obj, "create")?;
    }

    let normalized_objects: Vec<serde_json::Map<String, Value>> = objects
        .into_iter()
        .map(|obj| match tenant_scope.as_ref() {
            Some((scope_column, tenant_id)) => {
                normalize_create_object_for_tenant(obj, scope_column, Some(tenant_id))
            }
            None => Ok(obj),
        })
        .collect::<Result<Vec<_>, _>>()?;

    let on_conflict_action =
        parse_on_conflict_action(mutation_params.on_conflict_action.as_deref())?;
    let explicit_conflict_cols =
        parse_explicit_on_conflict_param(mutation_params.on_conflict.as_deref())?;
    if let Some(returning) = mutation_params.returning.as_deref() {
        parse_select_columns(returning).map_err(ApiError::parse_error)?;
    }

    // SECURITY: Check branch admin gate BEFORE acquiring connection
    let branch_ctx = extract_branch_from_headers(&headers)?;
    if branch_ctx.branch_name().is_some() && !auth.can_use_branching() {
        return Err(ApiError::forbidden(
            "Platform administrator role required for branch overlay writes",
        ));
    }

    // Acquire connection
    let mut conn = state
        .acquire_with_auth_rls_guarded(&auth, Some(&table_name))
        .await?;

    // Branch CoW Write: redirect inserts to overlay table
    if let Some(branch_name) = branch_ctx.branch_name() {
        let mut all_results: Vec<Value> = Vec::with_capacity(normalized_objects.len());
        for obj in normalized_objects {
            let pk_col = table.primary_key.as_deref().unwrap_or("id");
            let row_pk = match branch_insert_overlay_key(&obj, pk_col) {
                Ok(row_pk) => row_pk,
                Err(e) => {
                    let _ = conn.rollback_and_release().await;
                    return Err(e);
                }
            };
            let row_data = Value::Object(obj);

            let overlay_result = redirect_to_overlay(
                &mut conn,
                branch_name,
                &table_name,
                &row_pk,
                "insert",
                &row_data,
            )
            .await;
            if let Err(e) = overlay_result {
                let _ = conn.rollback_and_release().await;
                return Err(e);
            }
            all_results.push(row_data);
        }

        conn.release_checked()
            .await
            .map_err(|e| ApiError::from_pg_driver_error(&e, Some(&table_name)))?;

        if is_batch {
            return Ok((
