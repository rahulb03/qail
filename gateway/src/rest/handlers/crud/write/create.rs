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

