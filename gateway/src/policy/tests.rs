use super::*;
use crate::auth::AuthContext;
use qail_core::ast::{
    Action, CageKind, Expr, GroupByMode, LogicalOp, MergeAction, Operator, Qail, SortOrder, Value,
};

#[test]
fn test_policy_expands_user_id() {
    let engine = PolicyEngine::new();
    let auth = AuthContext {
        user_id: "user123".to_string(),
        role: "user".to_string(),
        tenant_id: None,
        claims: std::collections::HashMap::new(),
    };

    let result = engine.expand_filter("user_id = $user_id", &auth);
    assert_eq!(result, "user_id = 'user123'");
}

#[test]
fn test_policy_injects_filter() {
    let engine = PolicyEngine::new();
    let mut cmd = Qail::get("orders").columns(["id", "total"]);

    engine
        .inject_filter(&mut cmd, "user_id = 'user123'")
        .unwrap();

    assert_eq!(cmd.cages.len(), 1);
    assert!(matches!(cmd.cages[0].kind, CageKind::Filter));
    assert_eq!(cmd.cages[0].conditions.len(), 1);
}

#[test]
fn test_apply_policies_adds_filter() {
    let mut engine = PolicyEngine::new();
    engine.add_policy(PolicyDef {
        name: "tenant_isolation".to_string(),
        table: "orders".to_string(),
        filter: Some("user_id = $user_id".to_string()),
        role: None,
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });

    let auth = AuthContext {
        user_id: "user456".to_string(),
        role: "user".to_string(),
        tenant_id: None,
        claims: std::collections::HashMap::new(),
    };

    let mut cmd = Qail::get("orders").columns(["id"]);
    engine.apply_policies(&auth, &mut cmd).unwrap();

    // Check that filter was added
    assert_eq!(cmd.cages.len(), 1);
    let condition = &cmd.cages[0].conditions[0];
    assert_eq!(condition.left, Expr::Named("user_id".to_string()));
    assert_eq!(condition.value, Value::String("user456".to_string()));
}

#[test]
fn test_apply_policies_matches_role_case_insensitively() {
    let mut engine = PolicyEngine::new();
    engine.add_policy(PolicyDef {
        name: "operator_tenant_isolation".to_string(),
        table: "orders".to_string(),
        filter: Some("tenant_id = $tenant_id".to_string()),
        role: Some("operator".to_string()),
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });

    let auth = AuthContext {
        user_id: "user_case".to_string(),
        role: "Operator".to_string(),
        tenant_id: Some("tenant-1".to_string()),
        claims: std::collections::HashMap::new(),
    };

    let mut cmd = Qail::get("orders").columns(["id"]);
    engine.apply_policies(&auth, &mut cmd).unwrap();

    assert_eq!(cmd.cages.len(), 1);
    let condition = &cmd.cages[0].conditions[0];
    assert_eq!(condition.left, Expr::Named("tenant_id".to_string()));
    assert_eq!(condition.value, Value::String("tenant-1".to_string()));
}

#[test]
fn test_apply_policies_treats_cnt_as_read_operation() {
    let mut engine = PolicyEngine::new();
    engine.add_policy(PolicyDef {
        name: "orders_read".to_string(),
        table: "orders".to_string(),
        filter: None,
        role: None,
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });

    let auth = AuthContext {
        user_id: "user_cnt".to_string(),
        role: "user".to_string(),
        tenant_id: None,
        claims: std::collections::HashMap::new(),
    };

    let mut cmd = Qail::get("orders");
    cmd.action = Action::Cnt;
    let result = engine.apply_policies(&auth, &mut cmd);
    assert!(result.is_ok(), "cnt should be treated as read");
}

#[test]
fn test_apply_policies_recurses_into_cte_body() {
    let mut engine = PolicyEngine::new();
    engine.add_policy(PolicyDef {
        name: "orders_read".to_string(),
        table: "orders".to_string(),
        filter: Some("tenant_id = $tenant_id".to_string()),
        role: None,
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });

    let auth = AuthContext {
        user_id: "user_cte".to_string(),
        role: "user".to_string(),
        tenant_id: Some("tenant-1".to_string()),
        claims: std::collections::HashMap::new(),
    };

    let mut cmd =
        Qail::get("summary").with("summary", Qail::get("orders").columns(["id", "total"]));
    engine.apply_policies(&auth, &mut cmd).unwrap();

    let cte_body = &cmd.ctes[0].base_query;
    assert_eq!(cte_body.cages.len(), 1);
    let condition = &cte_body.cages[0].conditions[0];
    assert_eq!(condition.left, Expr::Named("tenant_id".to_string()));
    assert_eq!(condition.value, Value::String("tenant-1".to_string()));
}

#[test]
fn test_apply_policies_recurses_into_from_subquery_body() {
    let mut engine = PolicyEngine::new();
    engine.add_policy(PolicyDef {
        name: "orders_read".to_string(),
        table: "orders".to_string(),
        filter: Some("tenant_id = $tenant_id".to_string()),
        role: None,
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });

    let auth = AuthContext {
        user_id: "user_from".to_string(),
        role: "user".to_string(),
        tenant_id: Some("tenant-1".to_string()),
        claims: std::collections::HashMap::new(),
    };

    let mut cmd = Qail::get("o")
        .from_source(qail_core::ast::FromSource::subquery(
            Qail::get("orders").columns(["id", "total"]),
            "o",
        ))
        .columns(["id"]);
    engine.apply_policies(&auth, &mut cmd).unwrap();

    let Some(qail_core::ast::FromSource::Subquery { query, .. }) = &cmd.from_source else {
        panic!("FROM subquery kept");
    };
    assert_eq!(query.cages.len(), 1);
    let condition = &query.cages[0].conditions[0];
    assert_eq!(condition.left, Expr::Named("tenant_id".to_string()));
    assert_eq!(condition.value, Value::String("tenant-1".to_string()));
    // The derived alias itself carries no policy predicate.
    assert!(cmd.cages.is_empty());
}

#[test]
fn test_apply_policies_recurses_into_expression_subquery_body() {
    let mut engine = PolicyEngine::new();
    engine.add_policy(PolicyDef {
        name: "orders_open".to_string(),
        table: "orders".to_string(),
        filter: None,
        role: None,
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });
    engine.add_policy(PolicyDef {
        name: "source_tenant".to_string(),
        table: "source_orders".to_string(),
        filter: Some("tenant_id = $tenant_id".to_string()),
        role: None,
        operations: vec![OperationType::Read],
        allowed_columns: vec![],
        denied_columns: vec![],
    });

    let auth = AuthContext {
        user_id: "user_expr".to_string(),
        role: "user".to_string(),
        tenant_id: Some("tenant-1".to_string()),
        claims: std::collections::HashMap::new(),
    };

    let mut cmd = Qail::get("orders").columns(["id"]);
    cmd.columns.push(Expr::Subquery {
