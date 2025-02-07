//! Handler unit tests.

#[cfg(test)]
mod suite {
    use super::super::rpc::{
        RpcFunctionName, build_rpc_bound_sql, build_rpc_probe_sql, build_rpc_sql,
        enforce_rpc_name_contract, matches_positional_signature, select_matching_rpc_signature,
        signature_matches_call as signature_matches,
    };
    use super::super::{parse_prefer_header, primary_sort_for_cursor};
    use crate::server::RpcCallableSignature;
    use serde_json::json;
    use std::collections::HashSet;

    fn oid_for_test_type(type_name: &str) -> u32 {
        match type_name.trim().to_ascii_lowercase().as_str() {
            "bigint" => 20,
            "boolean" => 16,
            "integer" => 23,
            "json" => 114,
            "jsonb" => 3802,
            "text" => 25,
            "uuid" => 2950,
            "integer[]" => 1007,
            other => panic!("missing test OID mapping for {}", other),
        }
    }

    fn sig(
        total_args: usize,
        default_args: usize,
        variadic: bool,
        arg_names: &[Option<&str>],
        arg_types: &[&str],
        identity: &str,
    ) -> RpcCallableSignature {
        RpcCallableSignature {
            total_args,
            default_args,
            variadic,
            arg_names: arg_names
                .iter()
                .map(|n| n.map(|v| v.to_ascii_lowercase()))
                .collect(),
            arg_types: arg_types.iter().map(|t| t.to_ascii_lowercase()).collect(),
            arg_type_oids: arg_types
                .iter()
                .map(|type_name| oid_for_test_type(type_name))
                .collect(),
            variadic_element_oid: if variadic {
                arg_types
                    .last()
                    .and_then(|type_name| type_name.strip_suffix("[]"))
                    .map(oid_for_test_type)
            } else {
                None
            },
            identity_args: identity.to_string(),
            result_type: "jsonb".to_string(),
        }
    }

    #[test]
    fn primary_sort_defaults_to_id_asc() {
        let (col, desc) = primary_sort_for_cursor(None, "id");
        assert_eq!(col, "id");
        assert!(!desc);
    }

    #[test]
    fn primary_sort_uses_schema_pk_default() {
        let (col, desc) = primary_sort_for_cursor(None, "code");
        assert_eq!(col, "code");
        assert!(!desc);
    }

    #[test]
    fn primary_sort_parses_prefix_desc() {
        let (col, desc) = primary_sort_for_cursor(Some("-created_at,total:asc"), "id");
        assert_eq!(col, "created_at");
        assert!(desc);
    }

    #[test]
    fn primary_sort_parses_prefix_asc() {
        let (col, desc) = primary_sort_for_cursor(Some("+created_at"), "id");
        assert_eq!(col, "created_at");
        assert!(!desc);
    }

    #[test]
    fn primary_sort_parses_explicit_desc() {
        let (col, desc) = primary_sort_for_cursor(Some("created_at:desc,id:asc"), "id");
        assert_eq!(col, "created_at");
        assert!(desc);
    }

    #[test]
    fn primary_sort_parses_plain_col() {
        let (col, desc) = primary_sort_for_cursor(Some("created_at"), "id");
        assert_eq!(col, "created_at");
        assert!(!desc);
    }

    #[test]
    fn primary_sort_rejects_invalid_explicit_direction() {
        let (col, desc) = primary_sort_for_cursor(Some("created_at:sideways"), "id");
        assert_eq!(col, "id");
        assert!(!desc);
    }

    #[test]
    fn primary_sort_invalid_explicit_column_uses_default_asc() {
        let (col, desc) = primary_sort_for_cursor(Some("bad-col:desc"), "id");
        assert_eq!(col, "id");
        assert!(!desc);
    }

    #[test]
    fn build_rpc_sql_named_args() {
        let args = serde_json::json!({
            "tenant_id": "abc",
            "limit": 10
        });
        let function = RpcFunctionName::parse("api.search_orders").unwrap();
        let sql = build_rpc_sql(&function, Some(&args)).unwrap();
        assert!(sql.starts_with("SELECT * FROM \"api\".\"search_orders\"("));
        assert!(sql.contains("\"limit\" => 10"));
        assert!(sql.contains("\"tenant_id\" => 'abc'"));
    }

    #[test]
    fn build_rpc_probe_sql_uses_scalar_select_context() {
        let args = serde_json::json!({
            "tenant_id": "abc",
            "limit": 10
        });
        let function = RpcFunctionName::parse("api.search_orders").unwrap();
        let sql = build_rpc_probe_sql(&function, Some(&args)).unwrap();
