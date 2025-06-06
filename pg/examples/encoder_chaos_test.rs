//! PG Protocol Encoder Chaos Test
//!
//! Tests every Action variant in the AST encoder to ensure
//! none panic. Also tests edge-case ASTs with empty/huge columns,
//! deep filter chains, and boundary parameter counts.

use qail_core::ast::*;
use qail_pg::protocol::EncodeError;
use qail_pg::protocol::ast_encoder::AstEncoder;

#[allow(unused_variables, unused_assignments)]
fn main() {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let panics = 0u32;

    println!("═══════════════════════════════════════════════════");
    println!("  🧪 PG ENCODER CHAOS TEST");
    println!("═══════════════════════════════════════════════════");

    // ═══════════════════════════════════════════════════
    // 1. All DML Actions — must not panic
    // ═══════════════════════════════════════════════════
    println!("\n── 1. DML Action Encoding (must not panic) ──");

    let dml_tests: Vec<(&str, Qail)> = vec![
        ("GET basic", Qail::get("users")),
        (
            "GET with columns",
            Qail::get("users").columns(vec!["id", "name"]),
        ),
        (
            "GET with filter",
            Qail::get("users").filter("id", Operator::Eq, Value::String("abc".into())),
        ),
        ("GET with limit", Qail::get("users").limit(10)),
        ("GET with offset", Qail::get("users").offset(20)),
        ("GET with limit 0", Qail::get("users").limit(0)),
        ("GET with huge limit", Qail::get("users").limit(999999999)),
        ("GET with sort", Qail::get("users").order_asc("name")),
        (
            "GET with sort desc",
            Qail::get("users").order_desc("created_at"),
        ),
        ("CNT basic", {
            let mut q = Qail::get("users");
            q.action = Action::Cnt;
            q
        }),
        ("CNT with filter", {
            let mut q = Qail::get("users").filter("active", Operator::Eq, Value::Bool(true));
            q.action = Action::Cnt;
            q
        }),
        (
            "ADD basic",
            Qail::add("users").set_value("name", Value::String("test".into())),
        ),
        ("ADD multiple values", {
            Qail::add("users")
                .set_value("name", Value::String("test".into()))
                .set_value("age", Value::Int(25))
                .set_value("active", Value::Bool(true))
        }),
        (
            "SET basic",
            Qail::set("users")
                .set_value("name", Value::String("updated".into()))
                .filter("id", Operator::Eq, Value::String("abc".into())),
        ),
        (
            "DEL basic",
            Qail::del("users").filter("id", Operator::Eq, Value::String("abc".into())),
        ),
        // Edge: empty columns (SELECT *)
        ("GET empty columns", Qail::get("users")),
        // Edge: many columns
        ("GET 100 columns", {
            let cols: Vec<&str> = (0..100).map(|_| "col").collect();
            Qail::get("users").columns(cols)
        }),
        // Edge: chained filters
        ("GET 10 filters", {
            let mut q = Qail::get("users");
            for i in 0..10 {
                q = q.filter(format!("f{}", i), Operator::Eq, Value::Int(i));
            }
            q
        }),
        // Edge: all operators
        (
            "GET filter Eq",
            Qail::get("t").filter("a", Operator::Eq, Value::Int(1)),
        ),
        (
            "GET filter Neq",
            Qail::get("t").filter("a", Operator::Ne, Value::Int(1)),
        ),
        (
            "GET filter Gt",
            Qail::get("t").filter("a", Operator::Gt, Value::Int(1)),
        ),
        (
            "GET filter Gte",
            Qail::get("t").filter("a", Operator::Gte, Value::Int(1)),
        ),
        (
            "GET filter Lt",
            Qail::get("t").filter("a", Operator::Lt, Value::Int(1)),
