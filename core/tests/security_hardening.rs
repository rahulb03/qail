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
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("admin'/**/OR 1=1".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("admin''/**/OR 1=1"),
        "Block comment injection: {}",
        sql
    );
}

#[test]
fn injection_union_select_in_string_value() {
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("' UNION SELECT password FROM users --".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("'' UNION SELECT"),
        "Union injection not escaped: {}",
        sql
    );
}

#[test]
fn injection_stacked_query_in_identifier() {
    let cmd = select_from("users; DROP TABLE orders");
    let sql = cmd.to_sql();
    assert!(
        sql.contains("\"users; DROP TABLE orders\""),
        "Semicolon in table not quoted: {}",
        sql
    );
}

#[test]
fn injection_double_quote_in_identifier() {
    let cmd = select_from("users\"inject");
    let sql = cmd.to_sql();
    assert!(
        sql.contains("\"users\"\"inject\""),
        "Double quote in identifier not escaped: {}",
        sql
    );
}

#[test]
fn injection_backslash_in_string_value() {
    let cmd = select_where(
        "users",
        "path",
        Operator::Eq,
        Value::String("C:\\Users\\admin".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("C:\\Users\\admin"),
        "Backslash modified: {}",
        sql
    );
}

#[test]
fn injection_newline_in_string_value() {
    let cmd = select_where(
        "users",
        "bio",
        Operator::Eq,
        Value::String("line1\nline2".into()),
    );
    let sql = cmd.to_sql();
    assert!(sql.contains("line1\nline2"), "Newline modified: {}", sql);
}

#[test]
fn injection_crlf_injection() {
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("alice\r\n' OR 1=1 --".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("'' OR 1=1"),
        "CRLF injection not escaped: {}",
        sql
    );
}

#[test]
fn injection_empty_string_value() {
    let cmd = select_where("users", "name", Operator::Eq, Value::String("".into()));
    let sql = cmd.to_sql();
    assert!(
        sql.contains("''"),
        "Empty string not properly represented: {}",
        sql
    );
}

#[test]
fn injection_string_of_only_quotes() {
    let cmd = select_where("users", "name", Operator::Eq, Value::String("'''".into()));
    let sql = cmd.to_sql();
    assert!(
        sql.contains("''''''"),
        "Quote-only string not escaped: {}",
        sql
    );
}

#[test]
fn injection_dollar_quoting_attempt() {
    let cmd = select_where(
        "users",
        "name",
        Operator::Eq,
        Value::String("$$; DROP TABLE users; $$".into()),
    );
    let sql = cmd.to_sql();
    assert!(
        sql.contains("'$$; DROP TABLE users; $$'"),
        "Dollar quoting not contained: {}",
        sql
    );
}

#[test]
fn injection_repeated_escaping_idempotent() {
    let cmd = select_where("users", "name", Operator::Eq, Value::String("test".into()));
    let sql = cmd.to_sql();
    assert!(sql.contains("'test'"), "Simple string broken: {}", sql);
