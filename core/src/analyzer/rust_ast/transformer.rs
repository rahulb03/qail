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
        result.push_str(&format!("\n    .limit({})", limit));
    }

    result.push_str(";\n\n");
    result.push_str("// Execute with qail-pg driver:\n");
    result.push_str(&format!(
        "let rows: Vec<{}Row> = driver.query_as(&cmd).await?;",
        to_pascal_case(&table)
    ));

    result
}

fn transform_insert(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let (table, columns) = parse_insert_table_columns(&normalized)
        .unwrap_or_else(|| ("table".to_string(), Vec::new()));

    let mut set_values = String::new();
    for col in &columns {
        set_values.push_str(&format!("    .set_value(\"{}\", {}_value)\n", col, col));
    }
    if set_values.is_empty() {
        set_values = "    // Add .set_value(col, val) for each column\n".to_string();
    }

    format!(
        "use qail_core::ast::Qail;\n\n
         let cmd = Qail::add(\"{}\")\n{};\n\n
         let result = driver.execute(&cmd).await?;",
        table,
        set_values.trim_end()
    )
}

fn transform_update(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let (table, assignments) = parse_update_set_assignments(&normalized)
        .unwrap_or_else(|| ("table".to_string(), Vec::new()));

    let mut set_values = String::new();
    for (col, val) in assignments {
        set_values.push_str(&format!(
            "    .set_value(\"{}\", {})\n",
            col,
            rewrite_param_literal(&val)
        ));
    }
    if set_values.is_empty() {
        set_values = "    // Add .set_value(col, val) for each column\n".to_string();
    }

    format!(
        "use qail_core::ast::{{Qail, Operator}};\n\n
         let cmd = Qail::set(\"{}\")\n{}    .filter(\"id\", Operator::Eq, id);\n\n
         let result = driver.execute(&cmd).await?;",
        table, set_values
    )
}

fn transform_delete(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let table = parse_delete_table(&normalized).unwrap_or_else(|| "table".to_string());

    format!(
        "use qail_core::ast::{{Qail, Operator}};\n\n
         let cmd = Qail::del(\"{}\")\n    .filter(\"id\", Operator::Eq, id);\n\n
         let result = driver.execute(&cmd).await?;",
        table
    )
}

fn transform_create_table(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let table = parse_create_table_name(&normalized).unwrap_or_else(|| "table".to_string());

    format!(
        "use qail_core::ast::Qail;\n\n
         let cmd = Qail::make(\"{}\")\n    // Add column definitions with .column_def(name, type, constraints)\n;\n\n
         let result = driver.execute(&cmd).await?;",
        table
    )
}

fn transform_drop(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);

    if let Some((kind, name)) = parse_drop_object(&normalized) {
        if kind == "INDEX" {
            return format!(
                "use qail_core::ast::{{Qail, Action}};\n\n
                 let cmd = Qail {{ action: Action::DropIndex, table: \"{}\".into(), ..Default::default() }};\n\n
                 let result = driver.execute(&cmd).await?;",
                name
            );
        }

        return format!(
            "use qail_core::ast::{{Qail, Action}};\n\n
             let cmd = Qail {{ action: Action::Drop, table: \"{}\".into(), ..Default::default() }};\n\n
             let result = driver.execute(&cmd).await?;",
            name
        );
    }

    "// DROP object not yet mapped to QAIL".to_string()
}

fn transform_truncate(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
    let table = parse_truncate_table(&normalized).unwrap_or_else(|| "table".to_string());

    format!(
        "use qail_core::ast::Qail;\n\n
         let cmd = Qail::truncate(\"{}\");\n\n
         let result = driver.execute(&cmd).await?;",
        table
    )
}

fn transform_explain(sql: &str) -> String {
    let normalized = normalize_whitespace(sql);
