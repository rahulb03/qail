//! Adversarial Security Hardening Tests
//!
//! Covers every known SQL injection, encoding attack, value type confusion,
//! and operator abuse vector against the Qail AST transpiler.
//!
//! Attack classifications:
//!   1. Classic SQL Injection (string, identifier, comment)
//!   2. LIKE/Pattern Injection (wildcard, backslash)
//!   3. Encoding Attacks (null byte, unicode, BOM, RTL)
//!   4. Value Type Confusion (NaN, infinity, overflow, empty)
//!   5. Operator Abuse (BETWEEN, EXISTS, IN, raw SQL hatch)
//!   6. Cross-Site via SQL (XSS, HTML entities)
//!   7. Combined / Multi-Vector attacks

use qail_core::ast::*;
use qail_core::transpiler::{ToSql, ToSqlParameterized};

// ============================================================================
// Helpers — same pattern as transpiler_correctness.rs
// ============================================================================

fn filter_cage(conditions: Vec<Condition>) -> Cage {
    Cage {
        kind: CageKind::Filter,
        conditions,
        logical_op: LogicalOp::And,
    }
}

fn payload_cage(conditions: Vec<Condition>) -> Cage {
    Cage {
        kind: CageKind::Payload,
        conditions,
        logical_op: LogicalOp::And,
    }
}

fn cond(col: &str, op: Operator, val: Value) -> Condition {
    Condition {
        left: Expr::Named(col.to_string()),
        op,
        value: val,
        is_array_unnest: false,
    }
}

fn select_where(table: &str, col: &str, op: Operator, val: Value) -> Qail {
    Qail {
        action: Action::Get,
        table: table.to_string(),
        cages: vec![filter_cage(vec![cond(col, op, val)])],
        ..Default::default()
    }
}

fn select_from(table: &str) -> Qail {
    Qail {
        action: Action::Get,
        table: table.to_string(),
        ..Default::default()
    }
}

// ============================================================================
// 1. CLASSIC SQL INJECTION
// ============================================================================

#[test]
fn injection_single_quote_in_string_value() {
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("O'Brien".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("O''Brien"),
        "Single quote not escaped: {}",
        sql
    );
    assert!(
        !sql.contains("O'Brien'"),
        "Unescaped quote breaks syntax: {}",
        sql
    );
}

#[test]
fn injection_double_single_quote_in_string() {
    let cmd = select_where(
        "users",
        "bio",
        Operator::Eq,
        Value::String("it''s fine".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("it''''s fine"),
        "Double-escaped quotes: {}",
        sql
    );
}

#[test]
fn injection_semicolon_in_string_value() {
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("alice'; DROP TABLE users; --".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("alice''; DROP TABLE users; --"),
        "Semicolon injection not neutralized: {}",
        sql
    );
}

#[test]
fn injection_comment_in_string_value() {
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("admin'--".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("admin''--"),
        "Comment injection not escaped: {}",
        sql
    );
}

#[test]
fn injection_block_comment_in_string_value() {
