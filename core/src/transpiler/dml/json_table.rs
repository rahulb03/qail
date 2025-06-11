//! JSON_TABLE SQL generation.
//!
//! Preview only: `qail_pg`'s native encoder rejects `Action::JsonTable`, so
//! SQL rendered here is not what the driver executes.

use crate::ast::*;
use crate::transpiler::dialect::Dialect;
use crate::transpiler::traits::{SqlGenerator, escape_sql_string_literal};

struct JsonTableColumn {
    name: String,
    data_type: String,
    path: String,
}

/// QAIL Syntax: `jtable::orders.items [$[*]] :product_name=$.name,quantity=$.qty`
/// Generates:
/// ```sql
/// SELECT jt.* FROM orders,
/// JSON_TABLE(orders.items, '$[*]' COLUMNS (
///     product_name TEXT PATH '$.name',
///     quantity INT PATH '$.qty'
/// )) AS jt;
/// ```
pub fn build_json_table(cmd: &Qail, dialect: Dialect) -> String {
    let generator = dialect.generator();

    let parts: Vec<&str> = cmd.table.split('.').collect();
    let (source_table, source_col) = if parts.len() >= 2 {
        (parts[0], parts[1..].join("."))
    } else {
        // If no table is specified, treat as a column reference.
        ("_", cmd.table.clone())
    };

    let path = if let Some(cage) = cmd.cages.first() {
        if let CageKind::Filter = cage.kind {
            if let Some(cond) = cage.conditions.first() {
                // The "column" is actually the path without leading $
                match &cond.left {
                    Expr::Named(col) => {
                        if col.starts_with('$') {
                            col.clone()
                        } else {
                            format!("${}", col)
                        }
                    }
                    _ => "$[*]".to_string(),
                }
            } else {
                "$[*]".to_string()
            }
        } else {
            "$[*]".to_string()
        }
    } else {
        "$[*]".to_string()
    };

    let json_columns = json_table_columns(cmd);
    let column_defs = json_columns
        .iter()
        .map(|column| json_table_column_def(column, generator.as_ref()))
        .collect::<Result<Vec<_>, _>>();

    let column_defs = match column_defs {
        Ok(column_defs) => column_defs,
        Err(error) => return error,
    };

    if column_defs.is_empty() {
        return "/* ERROR: JSON_TABLE requires column definitions (e.g., :name=$.path) */"
            .to_string();
    }

    let source_ref = if source_table == "_" {
        generator.quote_identifier(&source_col)
    } else {
        format!(
            "{}.{}",
            generator.quote_identifier(source_table),
            generator.quote_identifier(&source_col)
        )
    };

    match dialect {
        Dialect::Postgres => {
            build_postgres_json_table(&*generator, source_table, &source_ref, &path, &column_defs)
        }
    }
}

fn json_table_columns(cmd: &Qail) -> Vec<JsonTableColumn> {
    cmd.columns
        .iter()
        .filter_map(|c| {
            match c {
