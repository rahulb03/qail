use super::ToSql;
use super::traits::{SqlGenerator, escape_sql_string_literal};
use crate::ast::*;
use crate::transpiler::identifier::{qualifier_for_column_path, qualifier_for_column_reference};

/// Context for parameterized query building.
#[derive(Debug, Default)]
pub struct ParamContext {
    /// Current parameter index (1-based).
    pub index: usize,
    /// Collected parameter values in order
    pub params: Vec<Value>,
    /// Names of named parameters in order (for :name → $n mapping)
    pub named_params: Vec<String>,
}

impl ParamContext {
    /// Create a new empty parameter context.
    pub fn new() -> Self {
        Self {
            index: 0,
            params: Vec::new(),
            named_params: Vec::new(),
        }
    }

    /// Add a value and return the placeholder for it.
    pub fn add_param(&mut self, value: Value, generator: &dyn SqlGenerator) -> String {
        self.index += 1;
        self.params.push(value);
        generator.placeholder(self.index)
    }

    /// Add a named parameter and return the placeholder for it.
    pub fn add_named_param(&mut self, name: String, generator: &dyn SqlGenerator) -> String {
        self.index += 1;
        self.named_params.push(name);
        generator.placeholder(self.index)
    }
}

/// Heuristic:
/// 1. Split by '.'
/// 2. If single part -> quote_identifier
/// 3. If multiple parts:
///    - If first part matches table name or any join alias -> Treat as "Table"."Col".
///    - Else -> Treat as "Col"->"Field" (JSON).
pub(crate) fn resolve_known_col_syntax(
    col: &str,
    cmd: &Qail,
    generator: &dyn SqlGenerator,
) -> Option<String> {
    let parts: Vec<&str> = col.split('.').collect();
    if parts.len() <= 1 {
        return None;
    }

    let first = parts[0];

    if let Some((sql_qualifier, consumed)) = qualifier_for_column_path(&cmd.table, &parts)
        && consumed < parts.len()
    {
        return Some(render_qualified_column(
            sql_qualifier,
            &parts[consumed..],
            generator,
        ));
    }

    let auxiliary_tables = cmd
        .joins
        .iter()
        .map(|join| join.table.as_str())
        .chain(cmd.from_tables.iter().map(String::as_str))
        .chain(cmd.using_tables.iter().map(String::as_str));

    for table_ref in auxiliary_tables {
        if let Some((sql_qualifier, consumed)) = qualifier_for_column_path(table_ref, &parts)
            && consumed < parts.len()
        {
            return Some(render_qualified_column(
                sql_qualifier,
                &parts[consumed..],
                generator,
            ));
        }

        if let Some(sql_qualifier) = qualifier_for_column_reference(table_ref, first) {
            return Some(render_qualified_column(
                sql_qualifier,
                &parts[1..],
                generator,
            ));
        }
    }

    None
}

fn resolve_col_syntax(col: &str, cmd: &Qail, generator: &dyn SqlGenerator) -> String {
    if col.starts_with('{') && col.ends_with('}') {
        return col[1..col.len() - 1].to_string();
    }

    let parts: Vec<&str> = col.split('.').collect();
    if parts.len() <= 1 {
        return generator.quote_identifier(col);
    }

    if let Some(sql) = resolve_known_col_syntax(col, cmd, generator) {
        return sql;
    }

    // Default: treated as JSON access on the first part
    let col_name = parts[0];
    let path = &parts[1..];
    generator.json_access(col_name, path)
