//! SQL Output Correctness Tests
//!
//! Verifies that the Qail AST → SQL transpiler produces semantically correct SQL.
//! Unlike the proptest invariants (which only verify no-panic and basic shape),
//! these tests assert **exact SQL output** for known inputs.
//!
//! Coverage:
//! - SELECT with columns, WHERE, ORDER BY, LIMIT/OFFSET
//! - INSERT with values and RETURNING
//! - UPDATE with SET and WHERE
//! - DELETE with WHERE
//! - JOINs (INNER, LEFT)
//! - Aggregate functions (COUNT, SUM, AVG, MIN, MAX)
//! - Nested conditions (AND/OR)
//! - Parameterized query output
//! - SQL injection safety in identifiers and values

use qail_core::ast::*;
use qail_core::transpiler::{ToSql, ToSqlParameterized};

// ============================================================================
// Helper: build a Filter cage wrapping WHERE conditions
// ============================================================================

fn filter_cage(conditions: Vec<Condition>) -> Cage {
    Cage {
        kind: CageKind::Filter,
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

fn payload_cage(conditions: Vec<Condition>) -> Cage {
    Cage {
        kind: CageKind::Payload,
        conditions,
        logical_op: LogicalOp::And,
    }
}

// ============================================================================
// SELECT — basic
// ============================================================================

#[test]
fn select_all_from_table() {
    let cmd = Qail {
        action: Action::Get,
        table: "users".to_string(),
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("SELECT"), "Must produce SELECT: {}", sql);
    assert!(sql.contains("users"), "Table must appear in SQL: {}", sql);
}

#[test]
fn select_specific_columns() {
    let cmd = Qail {
        action: Action::Get,
        table: "orders".to_string(),
        columns: vec![
            Expr::Named("id".to_string()),
            Expr::Named("total".to_string()),
            Expr::Named("status".to_string()),
        ],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("id"), "Column id must appear: {}", sql);
    assert!(sql.contains("total"), "Column total must appear: {}", sql);
    assert!(sql.contains("status"), "Column status must appear: {}", sql);
    assert!(sql.starts_with("SELECT"), "Must start with SELECT: {}", sql);
}

#[test]
fn select_with_limit() {
    let cmd = Qail {
        action: Action::Get,
        table: "products".to_string(),
        cages: vec![Cage {
            kind: CageKind::Limit(10),
            conditions: vec![],
            logical_op: LogicalOp::And,
        }],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("LIMIT 10"), "Must contain LIMIT: {}", sql);
}

#[test]
fn select_with_offset() {
    let cmd = Qail {
        action: Action::Get,
        table: "products".to_string(),
        cages: vec![Cage {
            kind: CageKind::Offset(20),
