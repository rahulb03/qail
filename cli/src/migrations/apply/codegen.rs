//! .qail → SQL code generation.

use anyhow::{Result, anyhow, bail};
use qail_core::ast::{
    Action, Constraint, Expr, FunctionDef, IndexDef, Qail, TriggerDef, TriggerEvent, TriggerTiming,
};
use qail_core::migrate::parse_qail;
use qail_core::migrate::policy::RlsPolicy;
#[cfg(test)]
use qail_core::migrate::schema::FkAction;
#[cfg(test)]
use qail_core::migrate::schema::GrantAction;
use qail_core::migrate::schema::{
    Comment, CommentTarget, EnumType, Extension, Grant, MigrationHint, ResourceDef,
    SchemaFunctionDef, SchemaTriggerDef, Sequence, ViewDef,
};
use qail_core::parser::grammar::ddl::parse_column_definition;
use qail_core::parser::schema::Schema;
use qail_core::transpiler::ToSql;

/// Parse a .qail schema file and generate SQL DDL.
///
/// Detects whether the content uses brace-based (`table foo { ... }`) or
/// paren-based (`table foo ( ... )`) format and routes to the appropriate parser.
///
/// - Brace-based: handled by `parse_qail()` + `migrate_schema_to_sql()` —
///   supports tables, indexes, functions, triggers, grants, `$$` blocks.
/// - Paren-based: handled by `Schema::parse()` + `schema.to_sql()` —
///   the established "schema.qail" format with `enable_rls` annotations.
/// - Fallback: `parse_functions_and_triggers()` for raw function/trigger blocks.
#[cfg(test)]
pub(super) fn parse_qail_to_sql(content: &str) -> Result<String> {
    // Detect format: look for `table <name> {` vs `table <name> (`
    let uses_braces = content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("table ") && trimmed.ends_with('{')
    });

    if uses_braces {
        // 1. Brace-based format: use the full migrate parser
        if let Ok(schema) = parse_qail(content) {
            let sql = migrate_schema_to_sql(&schema);
            if !sql.is_empty() {
                return Ok(sql);
            }
        }
    }

    // 2. Paren-based format (or brace parser failed): use Schema::parse
    match Schema::parse(content) {
        Ok(schema) => {
            if schema.tables.is_empty() && schema.policies.is_empty() && schema.indexes.is_empty() {
                return parse_functions_and_triggers(content);
            }
            Ok(schema.to_sql())
        }
        Err(_) => {
            // 3. Last resort: try brace parser even without brace detection
            //    (for files with only functions/triggers/grants)
            if !uses_braces && let Ok(schema) = parse_qail(content) {
                let sql = migrate_schema_to_sql(&schema);
                if !sql.is_empty() {
                    return Ok(sql);
                }
            }
            parse_functions_and_triggers(content)
        }
    }
}

/// Parse a `.qail` migration into strictly AST-executable commands.
///
/// This compiler intentionally fails on constructs that do not yet have
/// first-class AST/wire support in the migration executor, rather than
/// silently falling back to raw SQL execution.
pub(crate) fn parse_qail_to_commands_strict(content: &str) -> Result<Vec<Qail>> {
    let uses_braces = content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("table ") && trimmed.ends_with('{')
    });

    if uses_braces {
        match parse_qail(content) {
            Ok(schema) => return compile_migrate_schema_strict(&schema),
            Err(parse_err) => {
                if let Some(cmds) = parse_explicit_apply_commands(content)? {
                    return Ok(cmds);
                }
                return Err(anyhow!(parse_err));
            }
        }
    }

    if let Ok(schema) = Schema::parse(content) {
        return compile_parser_schema_strict(&schema);
    }

    if let Ok(schema) = parse_qail(content) {
        return compile_migrate_schema_strict(&schema);
    }

    if let Some(cmds) = parse_explicit_apply_commands(content)? {
        return Ok(cmds);
    }

    bail!("Could not parse migration into strict AST commands")
}

/// Render compiled commands back to SQL text (for receipts/checksums/guards).
pub(crate) fn commands_to_sql(cmds: &[Qail]) -> String {
    cmds.iter()
        .map(|cmd| cmd.to_sql())
        .collect::<Vec<_>>()
        .join(";\n")
}

fn compile_migrate_schema_strict(schema: &qail_core::migrate::schema::Schema) -> Result<Vec<Qail>> {
    validate_migrate_schema_for_strict_compile(schema)?;

    let (hint_cmds, hint_unsupported) = compile_migration_hints_strict(&schema.migrations)?;
    let (early_hint_cmds, late_hint_cmds): (Vec<Qail>, Vec<Qail>) = hint_cmds
        .into_iter()
        .partition(|cmd| is_early_hint_action(cmd.action));

    if !schema.resources.is_empty() {
        bail!(
            "Strict AST migration compiler rejects infrastructure resources in migration apply: {}. \
             Resources (bucket/queue/topic) are declarative infra objects, not executable database AST commands. \
             Move them to schema/deploy tooling and keep delta migrations database-only.",
            format_resource_summary(&schema.resources)
        );
    }

    if !schema.unsupported.is_empty() {
        bail!(
            "Strict AST migration compiler refuses a schema with `unsupported` objects \
             recorded by pull; recreating it would silently drop them:\n  {}",
            schema.unsupported.join("\n  ")
        );
    }

    let mut unsupported = Vec::new();
    unsupported.extend(hint_unsupported);
    if !unsupported.is_empty() {
        bail!(
            "Strict AST migration compiler does not support: {}",
            unsupported.join(", ")
        );
    }

    let mut cmds = Vec::new();
    let mut early_functions = Vec::new();
    let mut late_functions = Vec::new();
    for func in &schema.functions {
        if function_used_by_table_columns(schema, &func.name) {
            early_functions.push(func.clone());
        } else {
            late_functions.push(func.clone());
        }
    }

    // Order matters for dependency correctness:
    // explicit drop/rename hints -> extensions/types/sequences + table-default
    // functions -> tables/indexes -> views + remaining functions ->
    // triggers/policies/comments -> late hints.
    let declared_tables = schema
        .tables
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let (sequence_cmds, sequence_ownership_cmds) =
        compile_sequences_strict(&schema.sequences, &declared_tables)?;

    cmds.extend(early_hint_cmds);
    cmds.extend(compile_extensions_strict(&schema.extensions)?);
    cmds.extend(compile_enums_strict(&schema.enums)?);
    cmds.extend(sequence_cmds);
