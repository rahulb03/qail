use serde_json::Value;

use crate::middleware::ApiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BranchOverlayRowState {
    Absent,
    Visible,
    Deleted,
}

fn json_value_to_pk(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(_) | Value::Object(_) => Some(value.to_string()),
    }
}

fn ensure_pk_on_overlay_row(
    row: &mut Value,
    pk_column: &str,
    row_pk: &str,
) -> Result<(), ApiError> {
    if let Some(obj) = row.as_object_mut() {
        if let Some(existing) = obj.get(pk_column) {
            if existing
                .as_str()
                .map(str::to_string)
                .or_else(|| json_value_to_pk(existing))
                .as_deref()
                != Some(row_pk)
            {
                return Err(ApiError::internal(format!(
                    "Branch overlay row_data primary key '{}' does not match row_pk '{}'",
                    pk_column, row_pk
                )));
            }
        } else {
            obj.insert(pk_column.to_string(), Value::String(row_pk.to_string()));
        }
    }
    Ok(())
}

pub(crate) fn project_rows_to_selected_columns(data: &mut [Value], selected_columns: &[String]) {
    if selected_columns.is_empty() {
        return;
    }

    for row in data {
        let Some(obj) = row.as_object_mut() else {
            continue;
        };

        let mut source = std::mem::take(obj);
        let mut projected = serde_json::Map::new();
        for column in selected_columns {
            if let Some(value) = source.remove(column) {
                projected.insert(column.clone(), value);
            }
        }
        *obj = projected;
    }
}

async fn ensure_active_branch_exists(
    conn: &mut qail_pg::driver::PooledConnection,
    branch_name: &str,
) -> Result<(), ApiError> {
    let sql = qail_pg::driver::branch_sql::active_branch_exists_sql(branch_name);
    let rows = conn
        .get_mut()
        .map_err(|e| ApiError::internal(format!("Branch connection unavailable: {}", e)))?
        .simple_query(&sql)
        .await
        .map_err(|e| ApiError::internal(format!("Branch lookup failed: {}", e)))?;

    if rows.is_empty() {
        return Err(ApiError::not_found(format!("branch '{}'", branch_name)));
    }

    Ok(())
}

pub(crate) async fn read_branch_overlay_rows(
    conn: &mut qail_pg::driver::PooledConnection,
    branch_name: &str,
    table_name: &str,
) -> Result<Vec<qail_pg::PgRow>, ApiError> {
    ensure_active_branch_exists(conn, branch_name).await?;
    let sql = qail_pg::driver::branch_sql::read_overlay_sql(branch_name, table_name);
    conn.get_mut()
        .map_err(|e| ApiError::internal(format!("Branch connection unavailable: {}", e)))?
        .simple_query(&sql)
        .await
        .map_err(|e| ApiError::internal(format!("Branch overlay read failed: {}", e)))
}

fn required_overlay_string(
    row: &qail_pg::PgRow,
    name: &str,
    idx: usize,
) -> Result<String, ApiError> {
    let value = row
        .try_get_by_name::<String>(name)
        .ok()
        .or_else(|| row.get_string(idx))
        .ok_or_else(|| ApiError::internal(format!("Invalid branch overlay {} metadata", name)))?;
    if value.is_empty() {
        return Err(ApiError::internal(format!(
            "Invalid empty branch overlay {} metadata",
            name
        )));
    }
    Ok(value)
}

fn overlay_row_pk_and_operation_checked(
    row: &qail_pg::PgRow,
) -> Result<(String, String), ApiError> {
    let row_pk = required_overlay_string(row, "row_pk", 0)?;
    let operation = required_overlay_string(row, "operation", 1)?;
    Ok((row_pk, operation))
}

#[cfg(test)]
fn branch_overlay_row_state_from_ops<'a>(
    operations: impl IntoIterator<Item = (&'a str, &'a str)>,
    row_pk: &str,
) -> BranchOverlayRowState {
    let mut state = BranchOverlayRowState::Absent;

    for (overlay_pk, operation) in operations {
        if overlay_pk != row_pk {
            continue;
        }

        state = match operation {
            "insert" | "update" => BranchOverlayRowState::Visible,
            "delete" => BranchOverlayRowState::Deleted,
            _ => state,
        };
    }

    state
}

pub(crate) fn branch_overlay_row_state(
    rows: &[qail_pg::PgRow],
    row_pk: &str,
) -> Result<BranchOverlayRowState, ApiError> {
    let mut state = BranchOverlayRowState::Absent;

    for row in rows {
        let (overlay_pk, operation) = overlay_row_pk_and_operation_checked(row)?;
        if overlay_pk != row_pk {
            continue;
        }

        state = match operation.as_str() {
            "insert" | "update" => BranchOverlayRowState::Visible,
            "delete" => BranchOverlayRowState::Deleted,
            _ => {
                return Err(ApiError::internal(format!(
                    "Unknown branch overlay operation '{}'",
                    operation
                )));
            }
        };
    }

    Ok(state)
}

fn upsert_overlay_row(
    data: &mut Vec<Value>,
    data_map: &mut std::collections::HashMap<String, usize>,
    to_delete: &mut std::collections::HashSet<usize>,
    row_pk: &str,
    mut row: Value,
    pk_column: &str,
) -> Result<(), ApiError> {
    ensure_pk_on_overlay_row(&mut row, pk_column, row_pk)?;
    if let Some(&idx) = data_map.get(row_pk) {
        data[idx] = row;
        to_delete.remove(&idx);
    } else {
        let idx = data.len();
        data.push(row);
        data_map.insert(row_pk.to_string(), idx);
    }
    Ok(())
}

fn patch_overlay_row(
    data: &mut Vec<Value>,
    data_map: &mut std::collections::HashMap<String, usize>,
    to_delete: &mut std::collections::HashSet<usize>,
    row_pk: &str,
    mut patch: Value,
    pk_column: &str,
) -> Result<(), ApiError> {
    ensure_pk_on_overlay_row(&mut patch, pk_column, row_pk)?;
    if let Some(&idx) = data_map.get(row_pk) {
        to_delete.remove(&idx);
        let existing = &mut data[idx];
        match patch {
            Value::Object(patch_obj) => {
                if let Some(existing_obj) = existing.as_object_mut() {
                    existing_obj.extend(patch_obj);
                } else {
                    *existing = Value::Object(patch_obj);
                }
            }
            patch => {
                *existing = patch;
            }
        }
    } else {
        let idx = data.len();
        data.push(patch);
        data_map.insert(row_pk.to_string(), idx);
    }
    Ok(())
}
