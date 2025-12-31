//! PostgreSQL MERGE SQL generation.

use crate::ast::{
    Action, Condition, Expr, Merge, MergeAction, MergeMatchKind, MergeSource, Operator,
    OverridingKind, Qail, Value,
};
use crate::transpiler::conditions::{
    ConditionToSql, read_only_subquery_sql, resolve_known_col_syntax, slice_bounds_sql,
    subscript_sql, validate_read_only_subquery,
};
use crate::transpiler::dialect::Dialect;
use crate::transpiler::identifier::render_table_reference;
use crate::transpiler::traits::escape_sql_string_literal;
use crate::transpiler::{SqlGenerator, ToSql};
use std::collections::HashSet;

/// Generate PostgreSQL `MERGE` SQL.
pub fn build_merge(cmd: &Qail, dialect: Dialect) -> String {
    if dialect != Dialect::Postgres {
        return "-- MERGE is only supported by the PostgreSQL dialect".to_string();
    }

    let Some(merge) = &cmd.merge else {
        return "/* ERROR: MERGE requires source, ON conditions, and WHEN clauses */".to_string();
    };
    if merge.on.is_empty() {
        return "/* ERROR: MERGE requires at least one ON condition */".to_string();
    }
    if merge.clauses.is_empty() {
        return "/* ERROR: MERGE requires at least one WHEN clause */".to_string();
    }
    if let Some(error) = validate_merge_command_flags(cmd) {
        return format!("/* ERROR: {} */", error);
    }
    if let Some(error) = validate_merge_shape(merge) {
        return format!("/* ERROR: {} */", error);
    }

    let generator = dialect.generator();
    let reference_context = merge_reference_context(cmd, merge);
    let mut sql = String::new();
    push_cte_prefix(&mut sql, cmd, dialect);
    sql.push_str("MERGE INTO ");
    if cmd.only_table {
        sql.push_str("ONLY ");
    }
    sql.push_str(&generator.quote_identifier(&cmd.table));
    if let Some(alias) = &merge.target_alias {
        sql.push_str(" AS ");
        sql.push_str(&generator.quote_identifier(alias));
    }

    sql.push_str(" USING ");
    sql.push_str(&merge_source_sql(
        &merge.source,
        dialect,
        generator.as_ref(),
    ));

    sql.push_str(" ON ");
    sql.push_str(&conditions_sql(
        &merge.on,
        generator.as_ref(),
        &reference_context,
    ));

    for clause in &merge.clauses {
        sql.push_str(" WHEN ");
        sql.push_str(match clause.match_kind {
            MergeMatchKind::Matched => "MATCHED",
            MergeMatchKind::NotMatchedByTarget => "NOT MATCHED BY TARGET",
            MergeMatchKind::NotMatchedBySource => "NOT MATCHED BY SOURCE",
        });
        if !clause.condition.is_empty() {
            sql.push_str(" AND ");
            sql.push_str(&conditions_sql(
                &clause.condition,
                generator.as_ref(),
                &reference_context,
            ));
        }
        sql.push_str(" THEN ");
        sql.push_str(&merge_action_sql(
            &clause.action,
            generator.as_ref(),
            &reference_context,
        ));
    }

    sql.push_str(&crate::transpiler::conditions::returning_clause_sql(
        cmd,
        generator.as_ref(),
        |expr| expr_sql(expr, generator.as_ref(), &reference_context),
    ));

    sql
}

fn push_cte_prefix(sql: &mut String, cmd: &Qail, dialect: Dialect) {
    if cmd.ctes.is_empty() {
        return;
    }

    if cmd.ctes.iter().any(|cte| cte.recursive) {
        sql.push_str("WITH RECURSIVE ");
    } else {
        sql.push_str("WITH ");
    }

    let cte_parts = cmd
        .ctes
        .iter()
        .map(|cte| super::cte::build_single_cte(cte, dialect))
        .collect::<Vec<_>>();
    sql.push_str(&cte_parts.join(", "));
    sql.push(' ');
}

fn merge_reference_context(cmd: &Qail, merge: &Merge) -> Qail {
    let mut context = Qail::get(&cmd.table);
    if let Some(alias) = &merge.target_alias {
        context.table = format!("{} {}", cmd.table, alias);
    }

    match &merge.source {
        MergeSource::Table { name, alias, .. } => {
            let source_ref = if let Some(alias) = alias {
                format!("{} {}", name, alias)
            } else {
                name.clone()
            };
            context.from_tables.push(source_ref);
        }
        MergeSource::Query { alias, .. } => {
            if let Some(alias) = alias {
                context.from_tables.push(alias.clone());
            }
        }
    }

    context
}

fn merge_source_sql(
    source: &MergeSource,
    dialect: Dialect,
    generator: &dyn SqlGenerator,
) -> String {
    match source {
        MergeSource::Table { name, alias, only } => {
            let mut sql = String::new();
            if *only {
                sql.push_str("ONLY ");
            }
            if alias.is_some() {
                sql.push_str(&generator.quote_identifier(name));
            } else {
                sql.push_str(&render_table_reference(name, generator));
            }
            if let Some(alias) = alias {
                sql.push_str(" AS ");
                sql.push_str(&generator.quote_identifier(alias));
            }
            sql
        }
        MergeSource::Query { query, alias } => {
            let mut sql = format!("({})", query.to_sql_with_dialect(dialect));
            if let Some(alias) = alias {
                sql.push_str(" AS ");
                sql.push_str(&generator.quote_identifier(alias));
            }
            sql
        }
    }
}

fn conditions_sql(
    conditions: &[Condition],
    generator: &dyn SqlGenerator,
    context: &Qail,
) -> String {
    conditions
        .iter()
        .map(|condition| condition_sql(condition, generator, context))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn condition_sql(condition: &Condition, generator: &dyn SqlGenerator, context: &Qail) -> String {
    if condition.is_array_unnest {
        return condition.to_sql(generator, Some(context));
    }

    let left = expr_sql(&condition.left, generator, context);
    match condition.op {
        Operator::Fuzzy => {
            let value = fuzzy_pattern_sql(&condition.value, generator, context);
            format!("{left} {} {value}", generator.fuzzy_operator())
        }
        Operator::IsNull => format!("{left} IS NULL"),
        Operator::IsNotNull => format!("{left} IS NOT NULL"),
        Operator::In | Operator::NotIn => in_condition_sql(condition, &left, generator, context),
        Operator::Contains => {
            generator.json_contains(&left, &value_sql(&condition.value, generator, context))
        }
        Operator::KeyExists => {
            generator.json_key_exists(&left, &value_sql(&condition.value, generator, context))
        }
        Operator::JsonExists => {
            let path = json_path_arg(condition, generator, context);
            generator.json_exists(&left, &path)
        }
        Operator::JsonQuery => {
            let path = json_path_arg(condition, generator, context);
            format!("{} IS NOT NULL", generator.json_query(&left, &path))
        }
        Operator::JsonValue => {
            let path = json_path_arg(condition, generator, context);
            format!("{} IS NOT NULL", generator.json_value(&left, &path))
