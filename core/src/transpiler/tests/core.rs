//! Core SQL transpiler tests (SELECT, UPDATE, DELETE, INSERT).

use crate::parser::parse;
use crate::transpiler::ToSql;

#[test]
fn test_simple_select() {
    let cmd = parse("get users").unwrap();
    assert_eq!(cmd.to_sql(), "SELECT * FROM users");
}

#[test]
fn test_select_columns() {
    let cmd = parse("get users fields id, email, role").unwrap();
    assert_eq!(cmd.to_sql(), "SELECT id, email, role FROM users");
}

#[test]
fn test_select_with_where() {
    let cmd = parse("get users fields * where active = true").unwrap();
    assert_eq!(cmd.to_sql(), "SELECT * FROM users WHERE active = true");
}

#[test]
fn test_count_action_uses_count_projection() {
    let cmd = parse("count users fields id, email where active = true").unwrap();
    assert_eq!(
        cmd.to_sql(),
        "SELECT COUNT(*) FROM users WHERE active = true"
    );
}

#[test]
fn test_in_literal_list_uses_sql_in() {
    let cmd = parse("get users fields * where name in (\"O'Reilly\", \"Ada\")").unwrap();
    assert_eq!(
        cmd.to_sql(),
        "SELECT * FROM users WHERE name IN ('O''Reilly', 'Ada')"
    );
}

#[test]
fn test_not_in_literal_list_uses_sql_not_in() {
    let cmd = parse("get users fields * where role not in (\"guest\", \"banned\")").unwrap();
    assert_eq!(
        cmd.to_sql(),
        "SELECT * FROM users WHERE role NOT IN ('guest', 'banned')"
    );
}

#[test]
fn test_in_param_keeps_any_array_binding() {
    use crate::ast::*;

    let mut cmd = Qail::get("users");
    cmd.cages.push(Cage {
        kind: CageKind::Filter,
        conditions: vec![Condition {
            left: Expr::Named("id".to_string()),
            op: Operator::In,
            value: Value::Param(1),
            is_array_unnest: false,
        }],
        logical_op: LogicalOp::And,
    });

    assert_eq!(cmd.to_sql(), "SELECT * FROM users WHERE id = ANY($1)");
}

#[test]
fn test_select_with_limit() {
    let cmd = parse("get users fields * limit 10").unwrap();
    assert_eq!(cmd.to_sql(), "SELECT * FROM users LIMIT 10");
}

#[test]
fn test_builder_negative_limit_offset_do_not_wrap() {
    use crate::ast::Qail;

    let cmd = Qail::get("users").limit(-1).offset(-5);
    assert_eq!(cmd.to_sql(), "SELECT * FROM users LIMIT 0 OFFSET 0");
}

#[test]
fn test_select_with_order() {
    let cmd = parse("get users fields * order by created_at desc").unwrap();
    assert_eq!(cmd.to_sql(), "SELECT * FROM users ORDER BY created_at DESC");
}

#[test]
fn test_session_set_escapes_values() {
    let cmd = parse(
        "session set app.current_tenant_id = t1'; SET app.is_super_admin = 'true'; SELECT 'ok",
    )
    .unwrap();

    assert_eq!(
        cmd.to_sql(),
        "SET app.current_tenant_id = 't1''; SET app.is_super_admin = ''true''; SELECT ''ok'"
    );
}

#[test]
fn test_session_builder_escapes_malformed_setting_names() {
    use crate::ast::Qail;

    let cmd = Qail::session_set("statement_timeout; RESET ALL", "5000");
    assert_eq!(
        cmd.to_sql(),
        "SET \"statement_timeout; RESET ALL\" = '5000'"
    );
}

#[test]
