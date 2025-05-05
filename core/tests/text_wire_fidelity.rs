//! Text wire must decode to the exact AST it encoded, single and batch.

use proptest::prelude::*;
use qail_core::ast::builders::*;
use qail_core::ast::values::IntervalUnit;
use qail_core::ast::{
    Action, BinaryOp, CTEDef, Cage, CageKind, Constraint, CteMaterialization, Expr, FrameBound,
    FrameExclusion, IndexDef, JoinKind, LogicalOp, Operator, Qail, SetOp, SortOrder, Value,
    WindowFrame,
};
use qail_core::wire::*;

fn window(func: &str, frame: Option<WindowFrame>) -> Expr {
    Expr::Window {
        name: "w".to_string(),
        func: func.to_string(),
        params: vec![col("amount")],
        filter: None,
        partition: vec!["tenant_id".to_string()],
        order: vec![Cage {
            kind: CageKind::Sort(SortOrder::Desc),
            conditions: vec![eq("created_at", Value::Null)],
            logical_op: LogicalOp::And,
        }],
        frame,
    }
}

fn filtered_window() -> Expr {
    let mut expr = window("sum", None);
    if let Expr::Window { filter, .. } = &mut expr {
        *filter = Some(vec![eq("active", true)]);
    }
    expr
}

fn union_of(mut lhs: Qail, op: SetOp, rhs: Qail) -> Qail {
    lhs.set_ops.push((op, Box::new(rhs)));
    lhs
}

fn corpus() -> Vec<(&'static str, Qail)> {
    let base = || Qail::get("orders").columns(["id", "status"]);
    vec![
        ("plain select", base().where_eq("status", "paid").limit(10)),
        (
            "insert with values",
            Qail::add("rows")
                .set_value("id", 1)
                .set_value("status", "a"),
        ),
        (
            "insert returning",
            Qail::add("rows")
                .set_value("id", 1)
                .set_value("note", "it's")
                .returning(["id"]),
        ),
        (
            "upsert do update",
            Qail::add("rows")
                .set_value("id", 1)
                .set_value("status", "a")
                .on_conflict_update(&["id"], &[("status", col("excluded.status"))]),
        ),
        (
            "upsert do nothing",
            Qail::add("rows")
                .set_value("id", 1)
                .on_conflict_nothing(&["id"]),
        ),
        (
            "update",
            Qail::set("rows")
                .set_value("status", "b")
                .set_value("seen", true)
                .where_eq("id", 7),
        ),
        ("delete", Qail::del("rows").where_eq("id", 7)),
        (
            "union",
            union_of(
                base(),
                SetOp::Union,
                Qail::get("archived").columns(["id", "status"]),
            ),
        ),
        (
            "union all + intersect",
            union_of(
                union_of(base(), SetOp::UnionAll, base()),
                SetOp::Intersect,
                base(),
            ),
        ),
        (
            "except",
            union_of(base(), SetOp::Except, base().where_eq("status", "void")),
        ),
        ("distinct", {
            let mut q = base();
            q.distinct = true;
            q
        }),
        ("distinct on", base().distinct_on(["status"])),
        (
            "group by having",
            Qail::get("orders")
                .column("status")
                .column_expr(count().alias("n"))
                .group_by(["status"])
                .having_cond(cond(count().build(), Operator::Gt, 1)),
