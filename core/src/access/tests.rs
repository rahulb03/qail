use super::*;
use crate::ast::{Condition, Operator};
use crate::rls::SuperAdminToken;

fn read_policy(table: &str) -> AccessPolicy {
    AccessPolicy::new().with_table(
        table,
        TableAccessPolicy::new().allow_operations([AccessOperation::Read]),
    )
}

#[test]
fn deny_by_default_without_matching_table_policy() {
    let policy = AccessPolicy::new();
    let err = policy
        .check_command(&AccessContext::anonymous(), &Qail::get("orders"))
        .expect_err("missing table policy should fail closed");

    assert_eq!(err.kind, AccessErrorKind::NoPolicy);
    assert_eq!(err.operation, Some(AccessOperation::Read));
}

#[test]
fn role_and_scope_gates_are_enforced() {
    let policy = AccessPolicy::new().with_table(
        "orders",
        TableAccessPolicy::new()
            .allow_operations([AccessOperation::Read])
            .require_any_role(["operator", "admin"])
            .require_scopes(["orders:read"]),
    );

    let missing_role = AccessContext::subject("user-1").with_scope("orders:read");
    assert!(matches!(
        policy
            .check_command(&missing_role, &Qail::get("orders"))
            .expect_err("role gate should fail")
            .kind,
        AccessErrorKind::MissingRole { .. }
    ));

    let allowed = AccessContext::subject("user-1")
        .with_role("operator")
        .with_scope("orders:read");
    policy
        .check_command(&allowed, &Qail::get("orders"))
        .expect("matching role and scope should pass");
}

#[test]
fn read_column_allowlist_rejects_wildcard_and_denied_columns() {
    let policy = AccessPolicy::new().with_table(
        "users",
        TableAccessPolicy::new()
            .allow_operations([AccessOperation::Read])
            .read_columns(ColumnRule::only(["id", "email"])),
    );

    let wildcard = Qail::get("users");
    assert_eq!(
        policy
            .check_command(&AccessContext::anonymous(), &wildcard)
            .expect_err("implicit SELECT * should fail")
            .kind,
        AccessErrorKind::WildcardProjectionDenied
    );

    let denied = Qail::get("users").columns(["id", "password_hash"]);
    assert_eq!(
        policy
            .check_command(&AccessContext::anonymous(), &denied)
            .expect_err("password_hash should be denied")
            .kind,
        AccessErrorKind::ColumnDenied {
            column: "password_hash".to_string()
        }
    );

    let denied_filter =
        Qail::get("users")
            .columns(["id"])
            .filter("password_hash", Operator::Eq, "secret");
    assert_eq!(
        policy
            .check_command(&AccessContext::anonymous(), &denied_filter)
            .expect_err("filtering by a denied column should fail")
            .kind,
        AccessErrorKind::ColumnDenied {
            column: "password_hash".to_string()
        }
    );

    policy
        .check_command(
            &AccessContext::anonymous(),
            &Qail::get("users").columns(["id", "email"]),
        )
        .expect("allowed projection should pass");
}

#[test]
fn quoted_schema_table_refs_match_normalized_policy_keys() {
    let policy = AccessPolicy::new().with_table(
        "public.users",
        TableAccessPolicy::new()
            .allow_operations([AccessOperation::Read])
            .read_columns(ColumnRule::only(["id"])),
    );

    policy
        .check_command(
