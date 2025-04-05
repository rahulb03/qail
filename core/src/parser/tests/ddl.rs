#![allow(unused_imports)]
use crate::ast::*;
use crate::parser::parse;

// ========================================================================
// Schema Tests - V2 Syntax
// ========================================================================

#[test]
fn test_make_with_default_uuid() {
    let q = "make users id:uuid:pk:default=uuid()";
    let cmd = parse(q).unwrap();

    assert_eq!(cmd.action, Action::Make);
    assert_eq!(cmd.table, "users");
    assert_eq!(cmd.columns.len(), 1);

    if let Expr::Def {
        name,
        data_type,
        constraints,
    } = &cmd.columns[0]
    {
        assert_eq!(name, "id");
        assert_eq!(data_type, "uuid");
        assert!(constraints.contains(&Constraint::PrimaryKey));
        assert!(
            constraints
                .iter()
                .any(|c| matches!(c, Constraint::Default(v) if v == "uuid()"))
        );
    } else {
        panic!("Expected Expr::Def");
    }
}

#[test]
fn test_make_with_default_numeric() {
    let q = "make stats count:bigint:default=0";
    let cmd = parse(q).unwrap();

    assert_eq!(cmd.action, Action::Make);
    if let Expr::Def { constraints, .. } = &cmd.columns[0] {
        assert!(
            constraints
                .iter()
                .any(|c| matches!(c, Constraint::Default(v) if v == "0"))
        );
    } else {
        panic!("Expected Expr::Def");
    }
}

#[test]
fn test_make_with_casted_default_value() {
    let q = "make tenant_settings office_hours:jsonb:default='{}'::jsonb";
    let cmd = parse(q).unwrap();

    assert_eq!(cmd.action, Action::Make);
    if let Expr::Def { constraints, .. } = &cmd.columns[0] {
        assert!(
            constraints
                .iter()
                .any(|c| matches!(c, Constraint::Default(v) if v == "'{}'::jsonb"))
        );
    } else {
        panic!("Expected Expr::Def");
    }
}

#[test]
fn test_make_with_check_constraint() {
    let q = "make orders status:varchar:check=pending";
    // note: parser simplified check constraint to single token in taking_while1 or similar?
    // In parse_constraint: recognize(take_while1(|c| c != ',' && c != ':' && c != ' '))
    // So "check=pending" works.
    // What if we want "check=age>18"? "check=age>18" works if no spaces.
    let cmd = parse(q).unwrap();

    assert_eq!(cmd.action, Action::Make);
    if let Expr::Def {
        name, constraints, ..
    } = &cmd.columns[0]
    {
        assert_eq!(name, "status");
        let check = constraints
            .iter()
            .find(|c| matches!(c, Constraint::Check(_)));
        assert!(check.is_some());
        if let Some(Constraint::Check(vals)) = check {
            assert_eq!(vals[0], "pending");
        }
    } else {
        panic!("Expected Expr::Def");
    }
}

#[test]
fn test_make_composite_unique() {
    // make bookings user_id:uuid, schedule_id:uuid unique(user_id, schedule_id)
    let q = "make bookings user_id:uuid, schedule_id:uuid unique(user_id, schedule_id)";
    let cmd = parse(q).unwrap();

    assert_eq!(cmd.action, Action::Make);
    assert_eq!(cmd.table_constraints.len(), 1);
