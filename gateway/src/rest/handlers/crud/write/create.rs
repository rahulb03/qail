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
