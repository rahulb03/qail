//! Core Parser Chaos Test
//!
//! Throws every conceivable edge case at the QAIL parser:
//! - Unicode/emoji in identifiers and values
//! - SQL injection attempts
//! - Deeply nested filters
//! - Boundary values (limits, offsets)
//! - Malformed/incomplete queries
//! - Every action variant
//! - Stress-level nesting

use qail_core::parser::parse;

#[allow(unused_variables, unused_assignments)]
fn main() {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut panics = 0u32;

    println!("═══════════════════════════════════════════════════");
    println!("  🧪 CORE PARSER CHAOS TEST");
    println!("═══════════════════════════════════════════════════");

    // ═══════════════════════════════════════════════════
    // 1. Valid Queries — must parse without panic
    // ═══════════════════════════════════════════════════
    println!("\n── 1. Valid Queries (must parse Ok) ──");
    let valid_queries = vec![
        // Basic CRUD
        ("get users", "basic get"),
        ("get users fields id,name", "get with fields"),
        ("get users fields id,name limit 10", "get with limit"),
        (
            "get users fields id,name limit 10 offset 20",
            "get with limit+offset",
        ),
        ("count users", "count"),
        ("cnt users", "cnt alias"),
        ("add users", "add"),
        ("set users", "set"),
        ("del users", "del"),
        // Filters
        ("get users[name = 'Alice']", "filter eq string"),
        ("get users[age > 18]", "filter gt number"),
        ("get users[age >= 18]", "filter gte"),
        ("get users[age < 100]", "filter lt"),
        ("get users[active = true]", "filter bool"),
        ("get users[email = null]", "filter null"),
        ("get users[name != 'Bob']", "filter neq"),
        ("get users[name = 'Alice'][age > 18]", "chained filters"),
        // Sorting
        ("get users sort name:asc", "sort asc"),
        ("get users sort name:desc", "sort desc"),
        ("get users sort name:asc,age:desc", "multi sort"),
        // Aggregates
        ("get users fields count(id)", "aggregate count"),
        ("get users fields sum(age)", "aggregate sum"),
        ("get users fields avg(age)", "aggregate avg"),
        ("get users fields min(age),max(age)", "aggregate min/max"),
        // Joins
        (
            "get users join orders on users.id = orders.user_id",
            "inner join",
        ),
        (
            "get users left join orders on users.id = orders.user_id",
            "left join",
        ),
        // Parameters
        ("get users[id = $1]", "positional param"),
        ("get users[id = :user_id]", "named param"),
        // JSON values
        ("add users values {\"name\": \"test\"}", "json value"),
        // Interval
        ("get events[created_at > 24h]", "interval hours"),
        ("get events[created_at > 7d]", "interval days"),
        // DDL
        ("make users columns id:uuid,name:text", "make table"),
        ("drop users", "drop table"),
        // Transaction
        ("begin", "begin txn"),
        ("commit", "commit txn"),
        ("rollback", "rollback txn"),
        // Count with filter
        ("count users[active = true]", "count with filter"),
        // Limit edge cases
        ("get users limit 1", "limit 1"),
        ("get users limit 0", "limit 0"),
        ("get users limit 999999999", "huge limit"),
        ("get users offset 0", "offset 0"),
        // Case insensitivity
        ("GET users", "uppercase GET"),
        ("Get users", "mixed case Get"),
        ("COUNT users", "uppercase COUNT"),
    ];

    for (query, label) in &valid_queries {
        match std::panic::catch_unwind(|| parse(query)) {
            Ok(Ok(_)) => {
                pass += 1;
            }
            Ok(Err(e)) => {
                println!("  ❌ {} — parse error: {}", label, e);
                fail += 1;
            }
            Err(_) => {
                println!("  💀 {} — PANIC!", label);
                panics += 1;
            }
        }
    }
    println!(
        "  ✅ {}/{} valid queries parsed OK",
        pass,
        valid_queries.len()
    );

    // ═══════════════════════════════════════════════════
    // 2. Invalid Queries — must not panic (parse error is OK)
    // ═══════════════════════════════════════════════════
    println!("\n── 2. Invalid Queries (must not panic) ──");
    let invalid_start = pass + fail + panics;
    let invalid_queries = vec![
        // Empty / whitespace
        ("", "empty string"),
        ("   ", "whitespace only"),
        ("\n\t\r", "whitespace chars"),
        ("\0", "null byte"),
        ("\0\0\0", "triple null bytes"),
        // No action
        ("users", "missing action"),
        ("users fields id", "missing action with fields"),
        // SQL injection
        ("get users; DROP TABLE users;--", "SQL injection semicolon"),
        ("get users' OR 1=1 --", "SQL injection single quote"),
        ("get users\" OR 1=1 --", "SQL injection double quote"),
        ("get users UNION SELECT * FROM passwords", "union injection"),
        ("get users; DELETE FROM users WHERE 1=1", "delete injection"),
        (
            "get users[id = '1; DROP TABLE users']",
            "injection in filter value",
        ),
        // Malformed filters
        ("get users[", "unclosed bracket"),
        ("get users]", "orphan close bracket"),
        ("get users[=]", "filter missing field"),
        ("get users[name =]", "filter missing value"),
        ("get users[= 'val']", "filter missing field 2"),
        ("get users[]", "empty filter"),
