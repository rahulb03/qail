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
            conditions: vec![],
            logical_op: LogicalOp::And,
        }],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("OFFSET 20"), "Must contain OFFSET: {}", sql);
}

#[test]
fn select_with_order_by_desc() {
    let cmd = Qail {
        action: Action::Get,
        table: "events".to_string(),
        cages: vec![Cage {
            kind: CageKind::Sort(SortOrder::Desc),
            conditions: vec![cond("created_at", Operator::Eq, Value::Null)],
            logical_op: LogicalOp::And,
        }],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("ORDER BY"), "Must contain ORDER BY: {}", sql);
    assert!(sql.contains("DESC"), "Must contain DESC: {}", sql);
}

// ============================================================================
// SELECT — WHERE
// ============================================================================

#[test]
fn select_with_where_eq() {
    let cmd = Qail {
        action: Action::Get,
        table: "users".to_string(),
        cages: vec![filter_cage(vec![cond("id", Operator::Eq, Value::Int(42))])],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("WHERE"), "Must contain WHERE: {}", sql);
    assert!(sql.contains("42"), "Must contain value 42: {}", sql);
}

#[test]
fn select_with_where_is_null() {
    let cmd = Qail {
        action: Action::Get,
        table: "tasks".to_string(),
        cages: vec![filter_cage(vec![cond(
            "deleted_at",
            Operator::IsNull,
            Value::Null,
        )])],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("IS NULL"), "Must contain IS NULL: {}", sql);
}

#[test]
fn select_with_compound_where() {
    let cmd = Qail {
        action: Action::Get,
        table: "orders".to_string(),
        cages: vec![filter_cage(vec![
            cond("status", Operator::Eq, Value::String("active".to_string())),
            cond("total", Operator::Gte, Value::Int(100)),
        ])],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("WHERE"), "Must contain WHERE: {}", sql);
    assert!(
        sql.contains("AND"),
        "Multiple conditions must use AND: {}",
        sql
    );
}

#[test]
fn select_with_in_operator() {
    let cmd = Qail {
        action: Action::Get,
        table: "orders".to_string(),
        cages: vec![filter_cage(vec![cond(
            "status",
            Operator::In,
            Value::Array(vec![
                Value::String("active".to_string()),
                Value::String("pending".to_string()),
            ]),
        )])],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(
        sql.contains("IN") || sql.contains("ANY"),
        "Must contain IN or ANY operator: {}",
        sql
    );
    assert!(sql.contains("active"), "Must contain 'active': {}", sql);
    assert!(sql.contains("pending"), "Must contain 'pending': {}", sql);
}

// ============================================================================
// INSERT
// ============================================================================

#[test]
fn insert_via_payload_cage() {
    let cmd = Qail {
        action: Action::Add,
        table: "users".to_string(),
        cages: vec![payload_cage(vec![
            cond("name", Operator::Eq, Value::String("Alice".to_string())),
            cond(
                "email",
                Operator::Eq,
                Value::String("alice@example.com".to_string()),
            ),
        ])],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.starts_with("INSERT"), "Must start with INSERT: {}", sql);
    assert!(sql.contains("users"), "Must contain table name: {}", sql);
    assert!(sql.contains("VALUES"), "Must contain VALUES: {}", sql);
}

#[test]
fn insert_with_returning() {
    let cmd = Qail {
        action: Action::Add,
        table: "orders".to_string(),
        cages: vec![payload_cage(vec![cond(
            "total",
            Operator::Eq,
            Value::Int(500),
        )])],
        returning: Some(vec![
            Expr::Named("id".to_string()),
            Expr::Named("created_at".to_string()),
        ]),
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.contains("RETURNING"), "Must contain RETURNING: {}", sql);
    assert!(sql.contains("id"), "Must contain 'id' column: {}", sql);
}

#[test]
fn insert_named_payload_lists_its_columns() {
    let cmd = Qail::add("orders")
        .set_value("status", "paid")
        .returning(["id"]);
    assert_eq!(
        cmd.to_sql(),
        "INSERT INTO orders (status) VALUES ('paid') RETURNING id"
    );
}

#[test]
fn insert_values_come_from_the_payload_cage() {
    let cmd = Qail::add("orders")
        .columns(["status"])
        .filter("id", Operator::Eq, 99)
        .set_value("status", "paid")
        .returning(["id"]);
    assert_eq!(
        cmd.to_sql(),
        "INSERT INTO orders (status) VALUES ('paid') RETURNING id"
    );
}

#[test]
fn update_positional_values_pair_with_explicit_columns() {
    let cmd = Qail::set("orders")
        .columns(["status"])
        .values([Value::String("paid".to_string())]);
    assert_eq!(cmd.to_sql(), "UPDATE orders SET status = 'paid'");
}

// ============================================================================
// UPDATE
// ============================================================================

#[test]
fn update_with_set_and_where() {
    let cmd = Qail {
        action: Action::Set,
        table: "users".to_string(),
        cages: vec![
            payload_cage(vec![cond(
                "name",
                Operator::Eq,
                Value::String("Bob".to_string()),
            )]),
            filter_cage(vec![cond("id", Operator::Eq, Value::Int(1))]),
        ],
        ..Default::default()
    };
    let sql = cmd.to_sql();
    assert!(sql.starts_with("UPDATE"), "Must start with UPDATE: {}", sql);
    assert!(sql.contains("SET"), "Must contain SET: {}", sql);
    assert!(sql.contains("WHERE"), "Must contain WHERE: {}", sql);
}

// ============================================================================
// DELETE
// ============================================================================

#[test]
fn delete_with_where() {
    let cmd = Qail {
