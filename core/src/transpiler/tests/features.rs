//! Feature tests (DDL, Upsert, JSON operations, advanced features).

use crate::ast::*;
use crate::migrate::policy::RlsPolicy;
use crate::parser::parse;
use crate::transpiler::conditions::ParamContext;
use crate::transpiler::sql::postgres::PostgresGenerator;
use crate::transpiler::{ConditionToSql, Dialect, ToSql};

// ============= DDL Tests =============

#[test]
fn test_index_sql_basic() {
    let cmd = parse("index idx_email on users email").unwrap();
    let sql = cmd.to_sql();
    assert!(sql.contains("CREATE INDEX idx_email ON users"));
    assert!(sql.contains("email"));
}

#[test]
fn test_index_sql_unique() {
    let cmd = parse("index idx_unique_email on users email unique").unwrap();
    let sql = cmd.to_sql();
    assert!(sql.contains("CREATE UNIQUE INDEX"));
}

#[test]
fn test_index_fragments_validate_method_and_predicate() {
    let valid = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_lower_email".to_string(),
            table: "users".to_string(),
            columns: vec!["lower(email)".to_string()],
            unique: false,
            index_type: Some("btree".to_string()),
            include: vec![],
            concurrently: false,
            where_clause: Some("active = true".to_string()),
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        valid.to_sql_with_dialect(Dialect::Postgres),
        "CREATE INDEX idx_lower_email ON users USING btree (lower(email)) WHERE active = true"
    );

    let hnsw = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_docs_embedding".to_string(),
            table: "documents".to_string(),
            columns: vec!["embedding vector_l2_ops".to_string()],
            unique: false,
            index_type: Some("hnsw".to_string()),
            include: vec![],
            concurrently: false,
            where_clause: None,
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        hnsw.to_sql_with_dialect(Dialect::Postgres),
        "CREATE INDEX idx_docs_embedding ON documents USING hnsw (embedding vector_l2_ops)"
    );

    let ivfflat = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_docs_embedding_cosine".to_string(),
            table: "documents".to_string(),
            columns: vec!["embedding vector_cosine_ops".to_string()],
            unique: false,
            index_type: Some("ivf-flat".to_string()),
            include: vec![],
            concurrently: false,
            where_clause: None,
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        ivfflat.to_sql_with_dialect(Dialect::Postgres),
        "CREATE INDEX idx_docs_embedding_cosine ON documents USING ivfflat (embedding vector_cosine_ops)"
    );

    let quoted_column = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_bad".to_string(),
            table: "users".to_string(),
            columns: vec!["lower(email); DROP TABLE users; --".to_string()],
            unique: false,
            index_type: None,
            include: vec![],
            concurrently: false,
            where_clause: None,
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        quoted_column.to_sql_with_dialect(Dialect::Postgres),
        "CREATE INDEX idx_bad ON users (\"lower(email); DROP TABLE users; --\")"
    );

    let invalid_column = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_bad".to_string(),
            table: "users".to_string(),
            columns: vec!["lower(email)\0".to_string()],
            unique: false,
            index_type: None,
            include: vec![],
            concurrently: false,
            where_clause: None,
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        invalid_column.to_sql_with_dialect(Dialect::Postgres),
        "/* ERROR: Invalid index column */"
    );

    let invalid_method = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_bad".to_string(),
            table: "users".to_string(),
            columns: vec!["email".to_string()],
            unique: false,
            index_type: Some("btree; DROP TABLE users".to_string()),
            include: vec![],
            concurrently: false,
            where_clause: None,
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        invalid_method.to_sql_with_dialect(Dialect::Postgres),
        "/* ERROR: Invalid index method */"
    );

    let invalid_predicate = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_bad".to_string(),
            table: "users".to_string(),
            columns: vec!["email".to_string()],
            unique: false,
            index_type: Some("btree".to_string()),
            include: vec![],
            concurrently: false,
            where_clause: Some("active = true; DROP TABLE users; --".to_string()),
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        invalid_predicate.to_sql_with_dialect(Dialect::Postgres),
        "/* ERROR: Invalid index predicate */"
    );

    let invalid_nul_predicate = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_bad".to_string(),
            table: "users".to_string(),
            columns: vec!["email".to_string()],
            unique: false,
            index_type: Some("btree".to_string()),
            include: vec![],
            concurrently: false,
            where_clause: Some("active = true\0".to_string()),
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        invalid_nul_predicate.to_sql_with_dialect(Dialect::Postgres),
        "/* ERROR: Invalid index predicate */"
    );

    let covering_concurrent = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_users_email_cover".to_string(),
            table: "users".to_string(),
            columns: vec!["email".to_string()],
            unique: true,
            index_type: Some("btree".to_string()),
            include: vec!["name".to_string(), "created_at".to_string()],
            concurrently: true,
            where_clause: Some("deleted_at IS NULL".to_string()),
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        covering_concurrent.to_sql_with_dialect(Dialect::Postgres),
        "CREATE UNIQUE INDEX CONCURRENTLY idx_users_email_cover ON users USING btree (email) INCLUDE (name, created_at) WHERE deleted_at IS NULL"
    );

    let invalid_include = Qail {
        action: Action::Index,
        index_def: Some(Box::new(IndexDef {
            name: "idx_bad".to_string(),
            table: "users".to_string(),
            columns: vec!["email".to_string()],
            unique: false,
            index_type: None,
            include: vec!["lower(name)".to_string()],
            concurrently: false,
            where_clause: None,
            nulls_not_distinct: false,
            storage_params: vec![],
        })),
        ..Default::default()
    };
    assert_eq!(
        invalid_include.to_sql_with_dialect(Dialect::Postgres),
        "/* ERROR: Invalid index include column */"
    );
}

#[test]
fn test_composite_pk_sql() {
    // make order_items order_id:uuid, item_id:uuid primary key(order_id, item_id)
    let cmd = parse("make order_items order_id:uuid, item_id:uuid primary key(order_id, item_id)")
        .unwrap();
    let sql = cmd.to_sql();
    assert!(sql.contains("PRIMARY KEY (order_id, item_id)"));
}

#[test]
fn test_drop_column() {
    // Manual construction for DROP COLUMN
    let mut cmd = Qail::get("users");
    cmd.action = Action::DropCol;
    cmd.columns.push(Expr::Named("password".to_string()));
    let sql = cmd.to_sql_with_dialect(Dialect::Postgres);
    assert!(sql.contains("ALTER TABLE users DROP COLUMN password"));
}

#[test]
fn test_rename_column() {
    // Manual construction for RENAME COLUMN
    let mut cmd = Qail::get("users");
    cmd.action = Action::RenameCol;
    cmd.columns.push(Expr::Named("old_name".to_string()));
    cmd.cages.push(Cage {
        kind: CageKind::Filter,
        conditions: vec![Condition {
            left: Expr::Named("to".to_string()),
            op: Operator::Eq,
            value: Value::String("new_name".to_string()),
            is_array_unnest: false,
        }],
        logical_op: LogicalOp::And,
    });
    let sql = cmd.to_sql_with_dialect(Dialect::Postgres);
    assert!(sql.contains("ALTER TABLE users RENAME COLUMN old_name TO new_name"));
