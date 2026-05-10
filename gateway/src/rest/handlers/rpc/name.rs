use super::*;
use crate::server::RpcCallableSignature;

type RpcBindParams = Vec<Option<Vec<u8>>>;
type RpcParamTypeOids = Vec<u32>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct RpcFunctionName {
    schema: Option<String>,
    function: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct RpcBoundQuery {
    pub sql: String,
    pub params: RpcBindParams,
    pub param_type_oids: RpcParamTypeOids,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RpcSelectContext {
    Rows,
    Scalar,
}

impl RpcFunctionName {
    pub(in super::super) fn parse(input: &str) -> Result<Self, ApiError> {
        if input.trim().is_empty() {
            return Err(ApiError::parse_error("Function name is required"));
        }

        let segments: Vec<&str> = input.split('.').collect();
        if segments.is_empty()
            || segments.len() > 2
            || segments
                .iter()
                .any(|segment| !is_safe_ident_segment(segment))
        {
            return Err(ApiError::parse_error(
                "Invalid function name. Use [schema.]function with letters, numbers, and underscores.",
            ));
        }

        match segments.as_slice() {
            [function] => Ok(Self {
                schema: None,
                function: function.to_ascii_lowercase(),
            }),
            [schema, function] => Ok(Self {
                schema: Some(schema.to_ascii_lowercase()),
                function: function.to_ascii_lowercase(),
            }),
            _ => Err(ApiError::parse_error(
                "Invalid function name. Use [schema.]function with letters, numbers, and underscores.",
            )),
        }
    }

    pub(in super::super) fn is_schema_qualified(&self) -> bool {
        self.schema.is_some()
    }

    pub(in super::super) fn canonical(&self) -> String {
        if let Some(schema) = &self.schema {
            format!("{}.{}", schema, self.function)
        } else {
            self.function.clone()
        }
    }

    pub(in super::super) fn quoted(&self) -> String {
        if let Some(schema) = &self.schema {
            format!("{}.{}", quote_ident(schema), quote_ident(&self.function))
        } else {
            quote_ident(&self.function)
        }
    }

    pub(in super::super) fn schema_and_name(&self) -> Option<(&str, &str)> {
        self.schema
            .as_deref()
            .map(|schema| (schema, self.function.as_str()))
    }
}

fn normalized_rpc_arg_keys(
    map: &serde_json::Map<String, Value>,
) -> Result<Vec<(&String, String)>, ApiError> {
    let mut keys = Vec::with_capacity(map.len());
    let mut seen = std::collections::HashSet::new();

    for key in map.keys() {
        let normalized_key = key.to_ascii_lowercase();
        if !is_safe_ident_segment(&normalized_key) {
            return Err(ApiError::parse_error(format!(
                "Invalid RPC argument name '{}'",
                key
            )));
        }
        if !seen.insert(normalized_key.clone()) {
            return Err(ApiError::parse_error(format!(
                "Duplicate RPC argument name '{}'",
                normalized_key
            )));
        }
        keys.push((key, normalized_key));
    }

    keys.sort_by(|(_, left), (_, right)| left.cmp(right));
    Ok(keys)
}

#[cfg(test)]
pub(in super::super) fn json_literal_sql(value: &Value) -> Result<String, ApiError> {
    fn escape_sql_literal(val: &str) -> String {
        let clean = val
            .replace('\0', "")
            .replace('\\', "\\\\")
            .replace('\'', "''");
        format!("'{}'", clean)
    }

    match value {
        Value::Null => Ok("NULL".to_string()),
        Value::Bool(b) => Ok(if *b { "TRUE" } else { "FALSE" }.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(escape_sql_literal(s)),
        Value::Array(_) | Value::Object(_) => {
            let json = serde_json::to_string(value)
                .map_err(|e| ApiError::parse_error(format!("Invalid JSON value: {}", e)))?;
            Ok(format!("{}::jsonb", escape_sql_literal(&json)))
        }
    }
}

#[cfg(test)]
pub(in super::super) fn build_rpc_sql(
    function_name: &RpcFunctionName,
    args: Option<&Value>,
) -> Result<String, ApiError> {
    let call_target = build_rpc_call_target(function_name, args)?;
    Ok(format!("SELECT * FROM {}", call_target))
}

#[cfg(test)]
pub(in super::super) fn build_rpc_probe_sql(
    function_name: &RpcFunctionName,
    args: Option<&Value>,
) -> Result<String, ApiError> {
    let call_target = build_rpc_call_target(function_name, args)?;
    Ok(format!("SELECT {}", call_target))
}

pub(in super::super) fn build_rpc_bound_sql(
    function_name: &RpcFunctionName,
    args: Option<&Value>,
    signature: Option<&RpcCallableSignature>,
    scalar_context: bool,
) -> Result<RpcBoundQuery, ApiError> {
    let (call_target, params, param_type_oids) =
        build_rpc_bound_call_target(function_name, args, signature)?;
    if signature.is_some()
        && (param_type_oids.len() != params.len() || param_type_oids.contains(&0))
    {
        return Err(ApiError::internal(
            "Invalid RPC signature metadata: missing parameter type OID",
        ));
    }
    let sql = match if scalar_context {
        RpcSelectContext::Scalar
    } else {
        RpcSelectContext::Rows
    } {
        RpcSelectContext::Rows => format!("SELECT * FROM {}", call_target),
        RpcSelectContext::Scalar => format!("SELECT {}", call_target),
    };
    Ok(RpcBoundQuery {
        sql,
        params,
        param_type_oids,
    })
}

#[cfg(test)]
pub(in super::super) fn build_rpc_call_target(
    function_name: &RpcFunctionName,
    args: Option<&Value>,
) -> Result<String, ApiError> {
    let function_sql = function_name.quoted();

    let args_sql = match args {
        None => String::new(),
        Some(Value::Object(map)) => {
            let keys = normalized_rpc_arg_keys(map)?;
            let mut parts: Vec<String> = Vec::with_capacity(keys.len());
            for (key, normalized_key) in keys {
                let value_sql = json_literal_sql(
                    map.get(key)
                        .ok_or_else(|| ApiError::parse_error("Missing RPC argument value"))?,
                )?;
                parts.push(format!("{} => {}", quote_ident(&normalized_key), value_sql));
            }
            parts.join(", ")
        }
        Some(Value::Array(items)) => {
            let mut parts: Vec<String> = Vec::with_capacity(items.len());
            for item in items {
                parts.push(json_literal_sql(item)?);
            }
            parts.join(", ")
        }
        Some(other) => json_literal_sql(other)?,
    };

    if args_sql.is_empty() {
        Ok(format!("{}()", function_sql))
    } else {
        Ok(format!("{}({})", function_sql, args_sql))
    }
}

fn build_rpc_bound_call_target(
    function_name: &RpcFunctionName,
    args: Option<&Value>,
    signature: Option<&RpcCallableSignature>,
) -> Result<(String, RpcBindParams, RpcParamTypeOids), ApiError> {
    let function_sql = function_name.quoted();
    let mut params: RpcBindParams = Vec::new();
    let mut param_type_oids: RpcParamTypeOids = Vec::new();

    let args_sql = match args {
        None => empty_variadic_arg_sql(&mut params, &mut param_type_oids, signature)?
            .unwrap_or_default(),
        Some(Value::Object(map)) if map.is_empty() => {
            empty_variadic_arg_sql(&mut params, &mut param_type_oids, signature)?
                .unwrap_or_default()
        }
        Some(Value::Object(map)) => {
            let keys = normalized_rpc_arg_keys(map)?;
            let mut parts: Vec<String> = Vec::with_capacity(keys.len());
            for (key, normalized_key) in keys {
                let expected =
                    signature.and_then(|sig| signature_named_arg_info(sig, &normalized_key));
                let expr = build_rpc_param_expr(
                    &mut params,
                    &mut param_type_oids,
                    map.get(key)
                        .ok_or_else(|| ApiError::parse_error("Missing RPC argument value"))?,
                    expected,
                )?;
                parts.push(format!("{} => {}", quote_ident(&normalized_key), expr));
            }
            parts.join(", ")
        }
        Some(Value::Array(items)) if items.is_empty() => {
            empty_variadic_arg_sql(&mut params, &mut param_type_oids, signature)?
                .unwrap_or_default()
        }
        Some(Value::Array(items)) => {
            let mut parts: Vec<String> = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let expected = signature.and_then(|sig| signature_positional_arg_info(sig, idx));
                parts.push(build_rpc_param_expr(
                    &mut params,
                    &mut param_type_oids,
                    item,
                    expected,
                )?);
            }
            parts.join(", ")
        }
        Some(other) => {
            let expected = signature.and_then(|sig| signature_positional_arg_info(sig, 0));
            build_rpc_param_expr(&mut params, &mut param_type_oids, other, expected)?
        }
    };

    let call_target = if args_sql.is_empty() {
        format!("{}()", function_sql)
    } else {
        format!("{}({})", function_sql, args_sql)
    };

    Ok((call_target, params, param_type_oids))
}

fn empty_variadic_arg_sql(
    params: &mut Vec<Option<Vec<u8>>>,
    param_type_oids: &mut RpcParamTypeOids,
    signature: Option<&RpcCallableSignature>,
) -> Result<Option<String>, ApiError> {
    let Some(signature) = signature else {
        return Ok(None);
    };
    if !signature.variadic || signature.total_args != 1 {
        return Ok(None);
    }

    let oid = signature
        .arg_type_oids
