//! INSERT SQL generation.

use crate::ast::write_payload::{
    check_insert_shape, insert_columns, insert_values, simple_write_column,
};
use crate::ast::*;
use crate::transpiler::SqlGenerator;
use crate::transpiler::conditions::{ConditionToSql, output_expr_sql, returning_clause_sql};
use crate::transpiler::dialect::Dialect;

/// Shape errors echo column names. A name holding `*/` or `/*` would end or
/// nest the comment and leave the rest of the name as executable SQL.
pub(crate) fn shape_error_comment(error: &str) -> String {
    format!(
        "/* ERROR: {} */",
        error.replace("*/", "* /").replace("/*", "/ *")
    )
}

/// Generate INSERT INTO SQL with VALUES, ON CONFLICT, and RETURNING clauses.
pub fn build_insert(cmd: &Qail, dialect: Dialect) -> String {
    if cmd.validate_applied_insert_scope().is_err() {
        return crate::transpiler::INVALID_INSERT_SCOPE_SQL.to_string();
    }
    if let Err(error) = check_insert_shape(cmd, simple_write_column, |message| message) {
        return shape_error_comment(&error);
    }

    let generator = dialect.generator();
    let mut sql = super::cte::build_write_with_prefix(cmd, dialect);
    sql.push_str("INSERT INTO ");
    sql.push_str(&generator.quote_identifier(&cmd.table));

    let cols: Vec<String> = insert_columns(cmd)
        .into_iter()
        .map(|c| render_insert_column(c, generator.as_ref()))
        .collect();

    if !cols.is_empty() {
        sql.push_str(" (");
        sql.push_str(&cols.join(", "));
        sql.push(')');
    }

    // OVERRIDING clause for GENERATED columns
    if let Some(ref overriding) = cmd.overriding {
        match overriding {
            OverridingKind::SystemValue => sql.push_str(" OVERRIDING SYSTEM VALUE"),
            OverridingKind::UserValue => sql.push_str(" OVERRIDING USER VALUE"),
        }
    }

    // DEFAULT VALUES - insert a row with all defaults
    if cmd.default_values {
        sql.push_str(" DEFAULT VALUES");
    } else if let Some(ref source_query) = cmd.source_query {
        // INSERT...SELECT: use source_query if present
        use crate::transpiler::ToSql;
        sql.push(' ');
        sql.push_str(&source_query.to_sql_with_dialect(dialect));
    } else {
        let values: Vec<String> = insert_values(cmd)
            .iter()
            .map(|c| c.to_value_sql(generator.as_ref()))
            .collect();
        sql.push_str(" VALUES (");
        sql.push_str(&values.join(", "));
        sql.push(')');
    }

    // ON CONFLICT clause
    if let Some(on_conflict) = &cmd.on_conflict {
        sql.push_str(&build_on_conflict(
            on_conflict,
            &dialect,
            generator.as_ref(),
        ));
    }

    sql.push_str(&returning_clause_sql(cmd, generator.as_ref(), |expr| {
        output_expr_sql(expr, generator.as_ref())
    }));

    sql
}

/// Build ON CONFLICT clause (Postgres style)
fn build_on_conflict(
    on_conflict: &OnConflict,
    _dialect: &Dialect,
    generator: &dyn SqlGenerator,
) -> String {
    // Postgres supports ON CONFLICT.
    build_on_conflict_postgres(on_conflict, generator)
}

/// PostgreSQL style: ON CONFLICT (cols) DO UPDATE SET ... or DO NOTHING
fn build_on_conflict_postgres(on_conflict: &OnConflict, generator: &dyn SqlGenerator) -> String {
    let mut sql = String::from(" ON CONFLICT");
    match (&on_conflict.constraint, on_conflict.columns.is_empty()) {
        (Some(_), false) => {
            sql.push_str(" /* ERROR: conflict target has both columns and a constraint */");
        }
        (Some(constraint), true) if constraint.is_empty() || constraint.contains(['.', '\0']) => {
            sql.push_str(" /* ERROR: Invalid conflict constraint name */");
        }
        (Some(constraint), true) => {
            sql.push_str(" ON CONSTRAINT ");
            sql.push_str(&generator.quote_identifier(constraint));
        }
        // PostgreSQL omits the target entirely; `()` is a syntax error.
        (None, true) => {}
        (None, false) => {
            let cols: Vec<String> = on_conflict
                .columns
                .iter()
                .map(|c| generator.quote_identifier(c))
                .collect();
            sql.push_str(" (");
            sql.push_str(&cols.join(", "));
            sql.push(')');
        }
    }

    match &on_conflict.action {
        ConflictAction::DoNothing => {
            sql.push_str(" DO NOTHING");
        }
        ConflictAction::DoUpdate { assignments } => {
            sql.push_str(" DO UPDATE SET ");
            let sets: Vec<String> = assignments
                .iter()
                .map(|(col, expr)| {
                    format!(
                        "{} = {}",
                        generator.quote_identifier(col),
                        render_sql_expr(expr, generator)
                    )
                })
                .collect();
            sql.push_str(&sets.join(", "));
            if !on_conflict.where_conditions.is_empty() {
                let preds: Vec<String> = on_conflict
                    .where_conditions
                    .iter()
                    .map(|c| c.to_sql(generator, None))
