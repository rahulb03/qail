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
