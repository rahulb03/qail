use crate::ast::*;

const ORIGINAL_POINT_ID_PAYLOAD_KEY: &str = "_qail_original_point_id";

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// Trait for converting QAIL AST to Qdrant vector-search JSON.
pub trait ToQdrant {
    /// Convert a QAIL query into a Qdrant search/upsert/delete JSON body.
    fn to_qdrant_search(&self) -> String;
}

impl ToQdrant for Qail {
    fn to_qdrant_search(&self) -> String {
        let result = match self.action {
            Action::Get | Action::Search => build_qdrant_search(self),
            Action::Put | Action::Add | Action::Upsert => build_qdrant_upsert(self),
            Action::Scroll => build_qdrant_scroll(self),
            Action::Del => build_qdrant_delete(self),
            _ => {
                return format!(
                    "{{ \"error\": \"Action {:?} not supported for Qdrant\" }}",
                    self.action
                );
            }
        };

        result.unwrap_or_else(|err| qdrant_error(&err))
    }
}

fn qdrant_error(message: &str) -> String {
    format!("{{ \"error\": {} }}", json_string(message))
}

fn normalize_qdrant_field(raw: &str) -> &str {
    raw.trim().trim_matches('"').trim()
}

fn qdrant_requested_projection_segment<'a>(raw: &'a str, table: &str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed
    } else if let Some(rest) = trimmed
        .strip_prefix(table)
        .and_then(|rest| rest.strip_prefix('.'))
    {
        rest.trim()
    } else {
        trimmed
    }
}

fn qdrant_reserved_field_matches(raw: &str, reserved: &str) -> bool {
    normalize_qdrant_field(raw).eq_ignore_ascii_case(normalize_qdrant_field(reserved))
}

fn qdrant_projection_is_wildcard(raw: &str, table: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        return false;
    }
    trimmed == "*" || trimmed.strip_prefix(table).is_some_and(|rest| rest == ".*")
}

fn raw_named_qdrant_field(expr: &Expr) -> Result<&str, String> {
    let raw = match expr {
        Expr::Named(name) | Expr::Aliased { name, .. } => name.as_str(),
        other => {
            return Err(format!(
                "Qdrant fields must be named, got expression `{other}`"
            ));
        }
    };
    let field = normalize_qdrant_field(raw);
    if field.is_empty() {
        return Err("Qdrant field name cannot be empty".to_string());
    }
    Ok(raw)
}

fn named_qdrant_field(expr: &Expr) -> Result<&str, String> {
    Ok(normalize_qdrant_field(raw_named_qdrant_field(expr)?))
}

fn validate_json_payload_value(value: &serde_json::Value) -> Result<(), String> {
    match value {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if key.trim().is_empty() {
                    return Err("Qdrant JSON payload object keys cannot be empty".to_string());
                }
                validate_json_payload_value(value)?;
            }
            Ok(())
        }
        serde_json::Value::Array(items) => {
            for item in items {
                validate_json_payload_value(item)?;
            }
            Ok(())
        }
        serde_json::Value::Number(number) => {
            if let Some(value) = number.as_u64()
                && value > i64::MAX as u64
            {
                return Err(
                    "Qdrant JSON integer payload values must fit in signed 64-bit range"
                        .to_string(),
                );
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn point_id_to_json(value: &Value) -> Result<String, String> {
