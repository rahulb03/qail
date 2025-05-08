//! Live PostgreSQL regression tests for recursive CTE set-operation grouping.
//!
//! Default local target:
//!   podman start qail-pg18-lab
//!   cargo test -p qail-pg --test recursive_cte_live -- --ignored --nocapture
//!
//! Override with QAIL_RECURSIVE_CTE_HOST, QAIL_RECURSIVE_CTE_PORT,
//! QAIL_RECURSIVE_CTE_USER, QAIL_RECURSIVE_CTE_PASSWORD, and QAIL_RECURSIVE_CTE_DB.

use qail_core::ast::{
    Action, BinaryOp, CTEDef, Cage, CageKind, Condition, Expr, Join, JoinKind, LogicalOp, Operator,
    Qail, SetOp, Value,
};
use qail_pg::protocol::AstEncoder;
use qail_pg::{PgConnection, PgResult};

async fn connect_lab() -> PgResult<PgConnection> {
    let host = std::env::var("QAIL_RECURSIVE_CTE_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("QAIL_RECURSIVE_CTE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(55432);
    let user = std::env::var("QAIL_RECURSIVE_CTE_USER").unwrap_or_else(|_| "qail_lab".into());
    let database =
        std::env::var("QAIL_RECURSIVE_CTE_DB").unwrap_or_else(|_| "qail_engine_lab".into());
    let password =
        std::env::var("QAIL_RECURSIVE_CTE_PASSWORD").unwrap_or_else(|_| "qail_lab".into());

    PgConnection::connect_with_password(&host, port, &user, &database, Some(&password)).await
}

fn seed_select(table: &str) -> Qail {
    Qail::get(table).columns(["id", "depth", "path"])
}

fn depth_plus_one() -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Named("monster_tree.depth".to_string())),
        op: BinaryOp::Add,
        right: Box::new(Expr::Literal(Value::Int(1))),
        alias: Some("depth".to_string()),
    }
}

fn extended_path() -> Expr {
    let path_with_separator = Expr::Binary {
        left: Box::new(Expr::Named("monster_tree.path".to_string())),
        op: BinaryOp::Concat,
        right: Box::new(Expr::Literal(Value::String(">".to_string()))),
        alias: None,
    };

    let child_as_text = Expr::Cast {
        expr: Box::new(Expr::Named("qail_monster_edges.child_id".to_string())),
        target_type: "text".to_string(),
        alias: None,
    };

    Expr::Binary {
        left: Box::new(path_with_separator),
        op: BinaryOp::Concat,
        right: Box::new(child_as_text),
        alias: Some("path".to_string()),
    }
}

fn monster_recursive_cte() -> Qail {
    let mut base = seed_select("qail_monster_seed_a");
    base.set_ops.push((
        SetOp::UnionAll,
        Box::new(seed_select("qail_monster_seed_b")),
    ));
    base.set_ops.push((
        SetOp::UnionAll,
        Box::new(seed_select("qail_monster_seed_c")),
    ));

    let mut recursive = Qail::get("qail_monster_edges");
    recursive.columns = vec![
        Expr::Aliased {
            name: "qail_monster_edges.child_id".to_string(),
            alias: "id".to_string(),
        },
        depth_plus_one(),
        extended_path(),
    ];
    recursive.joins.push(Join {
        table: "monster_tree".to_string(),
        kind: JoinKind::Inner,
        on: Some(vec![Condition {
            left: Expr::Named("qail_monster_edges.parent_id".to_string()),
            op: Operator::Eq,
            value: Value::Column("monster_tree.id".to_string()),
            is_array_unnest: false,
        }]),
        on_true: false,
    });
    recursive.cages.push(Cage {
        kind: CageKind::Filter,
        conditions: vec![Condition {
            left: Expr::Named("monster_tree.depth".to_string()),
            op: Operator::Lt,
            value: Value::Int(3),
            is_array_unnest: false,
        }],
        logical_op: LogicalOp::And,
    });
    recursive
        .set_ops
        .push((SetOp::UnionAll, Box::new(seed_select("qail_monster_empty"))));
