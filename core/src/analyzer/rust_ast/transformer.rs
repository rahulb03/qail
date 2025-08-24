//! SQL to QAIL transformation using parser-backed semantic text scanning.
//!
//! This transformer intentionally avoids regex-heavy parsing and instead uses
//! top-level SQL clause parsing (quote/parenthesis aware) to reduce false
//! positives and keep output stable for code actions.

use super::utils::to_pascal_case;

/// Transform SQL string to QAIL builder code.
pub fn sql_to_qail(sql: &str) -> Result<String, String> {
    let sql = sql.trim();
    if sql.is_empty() {
        return Err("Empty SQL".to_string());
    }

    if starts_with_keyword(sql, "EXPLAIN") {
        return Ok(transform_explain(sql));
    }
    if starts_with_keyword(sql, "WITH") {
        return Ok(transform_cte_select(sql));
    }
    if starts_with_keyword(sql, "SELECT") {
        return Ok(transform_select(sql));
    }
    if starts_with_keyword(sql, "INSERT") {
        return Ok(transform_insert(sql));
    }
    if starts_with_keyword(sql, "UPDATE") {
        return Ok(transform_update(sql));
    }
    if starts_with_keyword(sql, "DELETE") {
        return Ok(transform_delete(sql));
    }
    if starts_with_keyword(sql, "CREATE TABLE") {
        return Ok(transform_create_table(sql));
    }
    if starts_with_keyword(sql, "DROP") {
        return Ok(transform_drop(sql));
    }
    if starts_with_keyword(sql, "TRUNCATE") {
        return Ok(transform_truncate(sql));
    }

    Ok("// SQL statement type not yet mapped to QAIL".to_string())
}

fn starts_with_keyword(sql: &str, keyword: &str) -> bool {
    let sql = sql.trim_start();
    let upper = sql.to_ascii_uppercase();
    let keyword = keyword.to_ascii_uppercase();
    if !upper.starts_with(&keyword) {
        return false;
    }

    let after = keyword.len();
    if after >= upper.len() {
        return true;
    }

    !upper
        .as_bytes()
        .get(after)
        .copied()
        .is_some_and(is_ident_byte)
}

fn transform_cte_select(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let (cte_name, inner_sql) = parse_first_cte(&normalized)
        .unwrap_or_else(|| ("cte".to_string(), "SELECT * FROM table".to_string()));

    let source_table =
        extract_table_name_from_select(&inner_sql).unwrap_or_else(|| "table".to_string());

    format!(
        "use qail_core::ast::{{Qail, Operator, Order}};\n\n
         // CTE '{}': define as separate query and pass it to .with(\"{}\", query)\n
         let {}_cte = Qail::get(\"{}\")
             .columns([\"*\"]);\n\n
         // Then reference CTE in main query using the alias\n\n
         let cmd = Qail::get(\"{}\")
             .columns([\"*\"]);\n\n
         // Execute with qail-pg driver:\n
         let rows: Vec<{}Row> = driver.query_as(&cmd).await?;",
        cte_name,
        cte_name,
        cte_name,
        source_table,
        cte_name,
        to_pascal_case(&cte_name)
    )
}

fn transform_select(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let parsed = parse_select(&normalized);

    let table = parsed.table;
    let columns = parsed.columns;
    let where_clause = parsed.where_clause;
    let order_by = parsed.order_by;
    let limit = parsed.limit;

    let mut result = String::new();
    result.push_str("use qail_core::ast::{Qail, Operator, Order};\n\n");
    result.push_str(&format!("let cmd = Qail::get(\"{}\")\n", table));
    result.push_str(&format!("    .columns([{}])", columns.join(", ")));

    if let Some(filter) = where_clause {
        for f in filter {
            result.push_str("\n    ");
            result.push_str(&f);
        }
    }

    if let Some((col, desc)) = order_by {
        let dir = if desc { "Desc" } else { "Asc" };
        result.push_str(&format!("\n    .order_by(\"{}\", Order::{})", col, dir));
    }

    if let Some(limit) = limit {
