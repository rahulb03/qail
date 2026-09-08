//! QAIL Schema Parser
//!
//! Parses .qail text format into Schema AST.
//!
//! ## Grammar
//! ```text
//! schema = { table_def | index_def | migration_hint }*
//!
//! table_def = "table" IDENT "{" column_def* "}"
//! column_def = IDENT TYPE constraint*
//! constraint = "primary_key" | "not_null" | "nullable" | "unique" | "default" VALUE
//!
//! index_def = ["unique"] "index" IDENT "on" IDENT "(" IDENT+ ")"
//!
//! migration_hint = "rename" PATH "->" PATH
//!                | "transform" EXPR "->" PATH
//!                | "drop" PATH ["confirm"]
//! ```

use super::policy::{PolicyPermissiveness, PolicyTarget, RlsPolicy};
use super::schema::TemporalKey;
use super::schema::{
    CheckComparisonOp, CheckConstraint, CheckExpr, Column, Comment, Deferrable, EnumType,
    ExclusionConstraint, Extension, FkAction, ForeignKeyOptions, Generated, Grant, Index,
    IndexMethod, MigrationHint, MultiColumnForeignKey, Privilege, ResourceDef, ResourceKind,
    Schema, SchemaFunctionDef, SchemaTriggerDef, Sequence, Table, ViewCheckOption, ViewDef,
};
use super::types::ColumnType;
use crate::ast::Expr;
use std::collections::{HashMap, HashSet};

/// Parse a .qail file into a Schema.
pub fn parse_qail(input: &str) -> Result<Schema, String> {
    let mut schema = Schema::new();
    let mut lines = input.lines().peekable();

    while let Some(line) = lines.next() {
        let line = line.trim();

        // Skip empty lines, # comments, -- comments, and version directives
        if is_blank_or_qail_comment(line) {
            continue;
        }

        if line.starts_with("table ") {
            let (table, consumed) = parse_table(line, &mut lines, &schema.enums)?;
            if schema.tables.contains_key(&table.name) {
                return Err(format!("duplicate table declaration '{}'", table.name));
            }
            schema.add_table(table);
            // consumed lines already processed
            let _ = consumed;
        } else if line.starts_with("unique index ") || line.starts_with("index ") {
            let index = parse_index(line)?;
            if schema
                .indexes
                .iter()
                .any(|existing| existing.name == index.name)
            {
                return Err(format!("duplicate index declaration '{}'", index.name));
            }
            schema.add_index(index);
        } else if line.starts_with("extension ") {
            let ext = parse_extension(line)?;
            schema.add_extension(ext);
        } else if line.starts_with("comment ") {
            let comment = parse_comment(line)?;
            schema.add_comment(comment);
        } else if line.starts_with("sequence ") {
            let seq = parse_sequence(line, &mut lines)?;
            if schema
                .sequences
                .iter()
                .any(|existing| existing.name == seq.name)
            {
                return Err(format!("duplicate sequence declaration '{}'", seq.name));
            }
            schema.add_sequence(seq);
        } else if line.starts_with("enum ") {
            let enum_type = parse_enum(line, &mut lines)?;
            if schema
                .enums
                .iter()
                .any(|existing| existing.name == enum_type.name)
            {
                return Err(format!("duplicate enum declaration '{}'", enum_type.name));
            }
            schema.add_enum(enum_type);
        } else if line.starts_with("view ") || line.starts_with("materialized view ") {
            let view = parse_view(line, &mut lines)?;
            if schema
                .views
                .iter()
                .any(|existing| existing.name == view.name)
            {
                return Err(format!("duplicate view declaration '{}'", view.name));
            }
            schema.add_view(view);
        } else if line.starts_with("function ") {
            let func = parse_function(line, &mut lines)?;
            if schema
                .functions
                .iter()
                .any(|existing| existing.name == func.name && existing.args == func.args)
            {
                return Err(format!(
                    "duplicate function declaration '{}({})'",
                    func.name,
                    func.args.join(", ")
                ));
            }
            schema.add_function(func);
        } else if line.starts_with("trigger ") {
            let trigger = parse_trigger(line)?;
            if schema
                .triggers
                .iter()
                .any(|existing| existing.name == trigger.name && existing.table == trigger.table)
            {
                return Err(format!(
                    "duplicate trigger declaration '{} on {}'",
                    trigger.name, trigger.table
                ));
            }
            schema.add_trigger(trigger);
        } else if line.starts_with("grant ") || line.starts_with("revoke ") {
            let grant = parse_grant(line)?;
            schema.add_grant(grant);
        } else if line.starts_with("rename ") {
            let hint = parse_rename(line)?;
            schema.add_hint(hint);
        } else if line.starts_with("transform ") {
            let hint = parse_transform(line)?;
            schema.add_hint(hint);
        } else if line.starts_with("drop ") {
            let hint = parse_drop(line)?;
            schema.add_hint(hint);
        } else if line.starts_with("bucket ") {
            let res = parse_resource(line, &mut lines, ResourceKind::Bucket)?;
            if schema
                .resources
                .iter()
                .any(|existing| existing.name == res.name)
            {
                return Err(format!("duplicate resource declaration '{}'", res.name));
            }
            schema.add_resource(res);
        } else if line.starts_with("queue ") {
            let res = parse_resource(line, &mut lines, ResourceKind::Queue)?;
            if schema
                .resources
                .iter()
                .any(|existing| existing.name == res.name)
            {
                return Err(format!("duplicate resource declaration '{}'", res.name));
            }
            schema.add_resource(res);
        } else if line.starts_with("topic ") {
            let res = parse_resource(line, &mut lines, ResourceKind::Topic)?;
            if schema
                .resources
                .iter()
                .any(|existing| existing.name == res.name)
            {
                return Err(format!("duplicate resource declaration '{}'", res.name));
            }
            schema.add_resource(res);
        } else if let Some(rest) = line.strip_prefix("unsupported ") {
            schema.unsupported.push(parse_comment_text(rest.trim())?);
        } else if line.starts_with("policy ") {
            let policy = parse_policy(line, &mut lines)?;
            if schema
                .policies
                .iter()
                .any(|existing| existing.name == policy.name && existing.table == policy.table)
            {
                return Err(format!(
                    "duplicate policy declaration '{} on {}'",
                    policy.name, policy.table
                ));
            }
            schema.add_policy(policy);
        } else {
            return Err(format!("Unknown statement: {}", line));
        }
    }

    Ok(schema)
}

/// Parse schema from a file or modular schema directory.
///
/// `path` may be:
/// - a single `.qail` file
/// - a directory containing one or more `.qail` modules
pub fn parse_qail_file(path: &str) -> Result<Schema, String> {
    let content = crate::schema_source::read_qail_schema_source(path)?;
    parse_qail(&content)
}

fn is_blank_or_qail_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("--")
}

/// Parse a table definition with columns.
fn parse_table<'a, I>(
    first_line: &str,
    lines: &mut std::iter::Peekable<I>,
    enum_types: &[EnumType],
) -> Result<(Table, usize), String>
where
    I: Iterator<Item = &'a str>,
{
    let rest = first_line
        .strip_prefix("table ")
        .ok_or("Expected 'table' prefix")?;
    let (name_part, after_open) = rest
        .split_once('{')
        .ok_or_else(|| "table declaration requires an opening '{'".to_string())?;
    if !after_open.trim().is_empty() {
        return Err("trailing content after table opening brace".to_string());
    }
    let name = name_part.trim().to_string();

    if name.is_empty() {
        return Err("Table name required".to_string());
    }
    // The header is `table <name> {` and nothing else. Anything after the
    // name would otherwise be swallowed INTO the name and reach DDL as
    // `CREATE TABLE listings owner=seller_id (...)`. Table attributes
    // (`enable_rls`, `force_rls`, `owner <col>`) live inside the block.
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '"')
    {
        return Err(format!(
            "Invalid table header '{}': attributes belong inside the block (e.g. `owner seller_id`)",
            name
        ));
    }

    let mut table = Table::new(&name);
    let mut consumed = 0;
    let mut found_closing_brace = false;
    let mut seen_columns = HashSet::new();

    for line in lines.by_ref() {
        consumed += 1;
        let line = line.trim();

        if let Some(after_close) = line.strip_prefix('}') {
            if !after_close.trim().is_empty() {
                return Err("trailing content after table closing brace".to_string());
            }
            found_closing_brace = true;
            break;
        }

        if is_blank_or_qail_comment(line) {
            continue;
        }

        // Table-level multi-column foreign key
        if line == "foreign_key"
            || line.starts_with("foreign_key ")
            || line.starts_with("foreign_key(")
        {
            let fk = parse_multi_column_fk(line)?;
            table.multi_column_fks.push(fk);
            continue;
        }

        // Table-level PostgreSQL 18 temporal key
        if line.starts_with("primary_key (")
            || line.starts_with("primary_key(")
            || line.starts_with("unique (")
            || line.starts_with("unique(")
        {
            let key = parse_temporal_key(line)?;
            table.temporal_keys.push(key);
            continue;
        }

        // `exclusion <name> EXCLUDE ...`: the third token is the SQL keyword, so
        // a column named `exclusion` (whose next token is a type) is unaffected.
        if let Some(exclusion) = parse_exclusion_line(line)? {
            if table
                .exclusions
                .iter()
                .any(|existing| existing.name == exclusion.name)
            {
                return Err(format!(
                    "duplicate exclusion constraint '{}' in table '{}'",
                    exclusion.name, name
                ));
            }
            table.exclusions.push(exclusion);
            continue;
        }

        // Table-level RLS directives
        if line == "enable_rls" {
            table.enable_rls = true;
            continue;
        }
        if line == "force_rls" {
            table.force_rls = true;
            continue;
        }
        if let Some(owner) = line.strip_prefix("owner ") {
            let owner = owner.trim();
            if owner.is_empty() || !owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!(
                    "Invalid owner column '{}' for table '{}'",
                    owner, name
                ));
            }
            if table.owner_column.is_some() {
                return Err(format!("Duplicate owner declaration for table '{}'", name));
            }
            table.owner_column = Some(owner.to_string());
            continue;
        }

        let col = parse_column(line, enum_types)?;
        if !seen_columns.insert(col.name.clone()) {
            return Err(format!(
                "duplicate column '{}' in table '{}'",
                col.name, name
            ));
        }
        table.columns.push(col);
    }

    if !found_closing_brace {
        return Err(format!("Unclosed table definition '{}'", name));
    }
    if let Some(owner) = table.owner_column.as_deref()
        && !table.columns.iter().any(|c| c.name == owner)
    {
        return Err(format!(
            "Owner column '{}' is not declared in table '{}'",
            owner, name
        ));
    }

    Ok((table, consumed))
}

/// `exclusion <name> EXCLUDE USING ...` inside a table block.
pub(crate) fn parse_exclusion_line(line: &str) -> Result<Option<ExclusionConstraint>, String> {
    let Some(rest) = line.strip_prefix("exclusion ") else {
        return Ok(None);
    };
    let rest = rest.trim_start();
    let Some((name, definition)) = rest.split_once(char::is_whitespace) else {
        return Ok(None);
    };
    let definition = definition.trim();
    let starts_with_exclude = definition
        .get(..7)
        .is_some_and(|keyword| keyword.eq_ignore_ascii_case("EXCLUDE"))
        && definition
            .get(7..)
            .is_some_and(|tail| tail.starts_with(char::is_whitespace));
    if !starts_with_exclude {
        return Ok(None);
    }
    if !is_native_identifier(name) {
        return Err(format!("invalid exclusion constraint name '{}'", name));
    }
    Ok(Some(ExclusionConstraint {
        name: name.to_string(),
        definition: definition.to_string(),
    }))
}

/// Parse a column definition.
fn parse_column(line: &str, enum_types: &[EnumType]) -> Result<Column, String> {
    let parts: Vec<&str> = line.split_whitespace().collect();

    if parts.len() < 2 {
        return Err(format!("Invalid column: {}", line));
    }

    let name = parts[0].to_string();
    let (data_type, type_end) = parse_column_type_prefix(&parts, enum_types, &name)?;

    let mut col = Column::new(&name, data_type);

    let mut i = type_end;
    let mut seen_primary_key = false;
    let mut nullability_option: Option<&str> = None;
    let mut seen_default = false;
    let mut seen_unique = false;
    let mut seen_generated = false;
    while i < parts.len() {
        match parts[i] {
            "primary_key" => {
                if seen_primary_key {
                    return Err(format!(
                        "duplicate primary_key option for column '{}'",
                        name
                    ));
                }
                if nullability_option == Some("nullable") {
                    return Err(format!(
                        "primary_key conflicts with nullable for column '{}'",
                        name
                    ));
                }
                seen_primary_key = true;
                col = col
                    .try_primary_key()
                    .map_err(|e| format!("{} (column '{}')", e, name))?;
            }
            "not_null" => {
                if let Some(existing) = nullability_option {
                    return Err(format!(
                        "conflicting nullability options '{}' and 'not_null' for column '{}'",
                        existing, name
                    ));
                }
                nullability_option = Some("not_null");
                col.nullable = false;
            }
            "nullable" => {
                if seen_primary_key {
                    return Err(format!(
                        "nullable conflicts with primary_key for column '{}'",
                        name
                    ));
                }
                if let Some(existing) = nullability_option {
                    return Err(format!(
                        "conflicting nullability options '{}' and 'nullable' for column '{}'",
                        existing, name
                    ));
                }
                nullability_option = Some("nullable");
                col.nullable = true;
            }
            "unique" => {
                if seen_unique {
                    return Err(format!("duplicate unique option for column '{}'", name));
                }
                seen_unique = true;
                col = col
                    .try_unique()
                    .map_err(|e| format!("{} (column '{}')", e, name))?;
            }
            "default" if i + 1 < parts.len() => {
                if seen_default {
                    return Err(format!("duplicate default option for column '{}'", name));
                }
                seen_default = true;
                let mut default_parts = Vec::new();
                i += 1;
                default_parts.push(parts[i]);
                while i + 1 < parts.len() && !is_column_constraint_keyword(parts[i + 1]) {
                    i += 1;
                    default_parts.push(parts[i]);
                }
                col.default = Some(default_parts.join(" "));
            }
            "default" => {
                return Err(format!("default requires a value for column '{}'", name));
            }
            s if s == "generated_identity"
                || s == "generated_by_default_identity"
                || s.starts_with("generated_identity(")
                || s.starts_with("generated_by_default_identity(") =>
            {
                if seen_generated {
                    return Err(format!("duplicate generated option for column '{}'", name));
                }
                seen_generated = true;
                let by_default = s.starts_with("generated_by_default_identity");
                col.generated = Some(if by_default {
                    Generated::ByDefaultIdentity
                } else {
                    Generated::AlwaysIdentity
                });
                if s.contains('(') {
                    let keyword = if by_default {
                        "generated_by_default_identity"
                    } else {
                        "generated_identity"
                    };
                    let inner = collect_paren_option(&parts, &mut i, keyword, &name)?;
                    col.identity_options = parse_identity_options(&inner, &name)?;
                }
            }
            s if s.starts_with("generated_stored(") || s.starts_with("generated_virtual(") => {
                if seen_generated {
                    return Err(format!("duplicate generated option for column '{}'", name));
                }
                seen_generated = true;
                let keyword = if s.starts_with("generated_stored(") {
                    "generated_stored"
                } else {
                    "generated_virtual"
                };
                let inner = collect_paren_option(&parts, &mut i, keyword, &name)?;
                if inner.is_empty() {
                    return Err(format!(
                        "{keyword} expression is empty for column '{}'",
                        name
                    ));
                }
                col.generated = Some(if keyword == "generated_stored" {
                    Generated::AlwaysStored(inner)
                } else {
                    Generated::AlwaysVirtual(inner)
                });
            }
            "collate" if i + 1 < parts.len() => {
                if col.collation.is_some() {
                    return Err(format!("duplicate collate option for column '{}'", name));
                }
                i += 1;
                col.collation = Some(parse_collation_token(parts[i], &name)?);
            }
            "collate" => {
                return Err(format!(
                    "collate requires a collation for column '{}'",
                    name
                ));
            }
            "references" => {
                let fk_str = if i + 1 < parts.len() {
                    i += 1;
                    parts[i]
                } else {
                    return Err(format!(
                        "foreign key reference target is required for column '{}'",
                        name
                    ));
                };

                let (table, column) = parse_fk_reference_target(fk_str)?;
                col = col.references(table, column);
                col = apply_fk_action_options(col, &parts, &mut i)?;
            }
            s if s.starts_with("references(") => {
                let inner = s
                    .strip_prefix("references(")
                    .and_then(|s| s.strip_suffix(')'))
                    .ok_or_else(|| format!("invalid foreign key reference target: {}", s))?;
                let (table, column) = inner
                    .split_once('.')
                    .ok_or_else(|| format!("invalid foreign key reference target: {}", s))?;
                if !is_native_table_ref(table.trim()) || !is_native_identifier(column.trim()) {
                    return Err(format!("invalid foreign key reference target: {}", s));
                }
                col = col.references(table.trim(), column.trim());
                col = apply_fk_action_options(col, &parts, &mut i)?;
            }
            s if s.starts_with("check(") => {
                // Parse check(expr) — expression may contain nested parens and spaces.
                // Keep consuming tokens until the outer `check(` parenthesis is balanced.
                let mut check_str = s.to_string();
                let mut quote = None;
                let mut depth = paren_delta_ignoring_quotes(s, &mut quote);

                while (depth > 0 || quote.is_some()) && i + 1 < parts.len() {
                    i += 1;
                    check_str.push(' ');
                    check_str.push_str(parts[i]);
                    depth += paren_delta_ignoring_quotes(parts[i], &mut quote);
                }
                if quote.is_some() {
                    return Err(format!(
                        "unterminated quote in check expression for column '{}'",
                        name
                    ));
                }
                if depth != 0 {
                    return Err(format!("unclosed check expression for column '{}'", name));
                }

                // Strip "check(" and trailing ")"
                let inner = check_str
                    .strip_prefix("check(")
                    .and_then(|s| s.strip_suffix(')'))
                    .ok_or_else(|| format!("invalid check expression for column '{}'", name))?
                    .trim();
                if inner.is_empty() {
                    return Err(format!("check expression is empty for column '{}'", name));
                }
                let expr = parse_check_expr_from_qail(inner).ok_or_else(|| {
                    format!("invalid check expression for column '{}': {}", name, inner)
                })?;
                push_column_check(&mut col, CheckConstraint::new(expr, None));
            }
            "check_name" if i + 1 < parts.len() => {
                i += 1;
                if let Some(check) = last_column_check_mut(&mut col) {
                    if check.name.is_some() {
                        return Err(format!("duplicate check_name for column '{}'", name));
                    }
                    check.name = Some(parts[i].to_string());
                } else {
                    return Err(format!(
                        "check_name requires a preceding check expression for column '{}'",
                        name
                    ));
                }
            }
            "check_name" => {
                return Err(format!("check_name requires a name for column '{}'", name));
            }
            // Foreign-key state is consumed right after `references`; here the
            // token belongs to the most recent CHECK.
            state @ ("not_valid" | "not_enforced") => {
                let Some(check) = last_column_check_mut(&mut col) else {
                    return Err(format!(
                        "{} requires a preceding check or foreign key for column '{}'",
                        state, name
                    ));
                };
                let flag = if state == "not_valid" {
                    &mut check.not_valid
                } else {
                    &mut check.not_enforced
                };
                if *flag {
                    return Err(format!("duplicate {} for column '{}'", state, name));
                }
                *flag = true;
            }
            _ => {
                return Err(format!(
                    "unknown column option '{}' for column '{}'",
                    parts[i], name
                ));
            }
        }
        i += 1;
    }

    Ok(col)
}

fn paren_delta_ignoring_quotes(raw: &str, quote: &mut Option<char>) -> i32 {
    let mut delta = 0i32;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = *quote {
            if ch == q {
                if chars.peek().is_some_and(|next| *next == q) {
                    chars.next();
                } else {
                    *quote = None;
                }
            }
            continue;
        }

        match ch {
            '\'' | '"' => *quote = Some(ch),
            '(' => delta += 1,
            ')' => delta -= 1,
            _ => {}
        }
    }

    delta
}

/// Join `parts[*i..]` until the `keyword(...)` group is balanced; returns the
/// trimmed text inside the parentheses and leaves `*i` on its last token.
fn collect_paren_option(
    parts: &[&str],
    i: &mut usize,
    keyword: &str,
    column: &str,
) -> Result<String, String> {
    let first = parts[*i];
    let mut text = first.to_string();
    let mut quote = None;
    let mut depth = paren_delta_ignoring_quotes(first, &mut quote);
    while (depth > 0 || quote.is_some()) && *i + 1 < parts.len() {
        *i += 1;
        text.push(' ');
        text.push_str(parts[*i]);
        depth += paren_delta_ignoring_quotes(parts[*i], &mut quote);
    }
    if quote.is_some() {
        return Err(format!(
            "unterminated quote in {keyword} expression for column '{column}'"
        ));
    }
    if depth != 0 {
        return Err(format!(
            "unclosed {keyword} expression for column '{column}'"
        ));
    }
    let inner = text
        .strip_prefix(keyword)
        .and_then(|s| s.strip_prefix('('))
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| format!("invalid {keyword} expression for column '{column}'"))?;
    Ok(inner.trim().to_string())
}

/// `start N increment N minvalue N maxvalue N cache N cycle` (any order, each once).
fn parse_identity_options(raw: &str, column: &str) -> Result<crate::ast::IdentityOptions, String> {
    let mut options = crate::ast::IdentityOptions::default();
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let mut seen = HashSet::new();
    let mut i = 0;
    while i < tokens.len() {
        let key = tokens[i];
        if !seen.insert(key) {
            return Err(format!(
                "duplicate identity option '{key}' for column '{column}'"
            ));
        }
        if key == "cycle" {
            options.cycle = true;
            i += 1;
            continue;
        }
        let value = tokens
            .get(i + 1)
            .and_then(|v| v.parse::<i64>().ok())
            .ok_or_else(|| {
                format!("identity option '{key}' requires an integer for column '{column}'")
            })?;
        match key {
            "start" => options.start = Some(value),
            "increment" => options.increment = Some(value),
            "minvalue" => options.min_value = Some(value),
            "maxvalue" => options.max_value = Some(value),
            "cache" => options.cache = Some(value),
            _ => {
                return Err(format!(
                    "unknown identity option '{key}' for column '{column}'"
                ));
            }
        }
        i += 2;
    }
    if options.is_empty() {
        return Err(format!("empty identity options for column '{column}'"));
    }
    Ok(options)
}

/// `"C"` (doubled quotes escape) or a bare `name` / `schema.name`.
fn parse_collation_token(token: &str, column: &str) -> Result<String, String> {
    if let Some(inner) = token.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        let mut out = String::new();
        let mut chars = inner.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '"' && chars.next() != Some('"') {
                return Err(format!("invalid collation '{token}' for column '{column}'"));
            }
            out.push(ch);
        }
        if out.is_empty() {
            return Err(format!("empty collation for column '{column}'"));
        }
        return Ok(out);
    }
    let valid = !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !valid {
        return Err(format!("invalid collation '{token}' for column '{column}'"));
    }
    Ok(token.to_string())
}

fn parse_column_type_prefix(
    parts: &[&str],
    enum_types: &[EnumType],
    column_name: &str,
) -> Result<(ColumnType, usize), String> {
    let max_end = parts.len().min(5);
    for end in (2..=max_end).rev() {
        let type_str = parts[1..end].join(" ");
        if let Ok(data_type) = type_str.parse::<ColumnType>() {
            return Ok((data_type, end));
        }
        if let Some(et) = enum_types.iter().find(|e| e.name == type_str) {
            return Ok((
                ColumnType::Enum {
                    name: et.name.clone(),
                    values: et.values.clone(),
                },
                end,
            ));
        }
    }

    Err(format!(
        "Unknown column type '{}' for column '{}'",
        parts[1], column_name
    ))
}

/// Parse an index definition.
fn parse_index(line: &str) -> Result<Index, String> {
    let (is_unique, rest) = if let Some(rest) = line.strip_prefix("unique index ") {
        (true, rest)
    } else {
        (
            false,
            line.strip_prefix("index ")
                .ok_or("Expected 'index' prefix")?,
        )
    };
    let (concurrently, rest) = if let Some(rest) = rest.strip_prefix("concurrently ") {
        (true, rest)
    } else {
        (false, rest)
    };

    let parts: Vec<&str> = rest.splitn(2, " on ").collect();
    if parts.len() != 2 {
        return Err(format!("Invalid index: {}", line));
    }

    let name = parts[0].trim().to_string();
    if name.is_empty() {
        return Err("index name is required".to_string());
    }
    if !is_native_table_ref(&name) {
        return Err(format!("invalid index name '{}'", name));
    }
    let rest = parts[1];

    let paren_start = rest.find('(').ok_or("Missing ( in index")?;
    let paren_end = find_matching_paren(rest, paren_start).ok_or("Missing ) in index")?;

    let before_cols = rest[..paren_start].trim();
    let (table, method) = if let Some((tbl, method)) = before_cols.split_once(" using ") {
        (
            tbl.trim().to_string(),
            Some(parse_index_method_str(method)?),
        )
    } else {
        (before_cols.to_string(), None)
    };
    if table.trim().is_empty() {
        return Err("index table is required".to_string());
    }
    if !is_native_table_ref(&table) {
        return Err(format!("invalid index table '{}'", table));
    }
    let cols_str = &rest[paren_start + 1..paren_end];
    let columns: Vec<String> = split_top_level_csv(cols_str)?;
    if columns.is_empty() {
        return Err("index columns are required".to_string());
    }

    // Detect expression indexes: columns contain parentheses like "(lower(email))"
    let has_expressions = columns
        .iter()
        .any(|c| c.starts_with('(') || c.contains("("));

    let mut index = if has_expressions {
        Index::expression(&name, &table, columns)
    } else {
        Index::new(&name, &table, columns)
    };
    if is_unique {
        index.unique = true;
    }
    if let Some(method) = method {
        index.method = method;
    }
    if concurrently {
        index.concurrently = true;
    }

    let mut trailing = rest[paren_end + 1..].trim();
    if let Some(include_rest) = trailing.strip_prefix("include ") {
        let include_rest = include_rest.trim_start();
        if !include_rest.starts_with('(') {
            return Err("index include clause requires column list".to_string());
        }
        let include_end =
            find_matching_paren(include_rest, 0).ok_or("Missing ) in index include")?;
        let include_cols = split_top_level_csv(&include_rest[1..include_end])?;
        if include_cols.is_empty() {
            return Err("index include columns are required".to_string());
        }
        index.include = include_cols;
        trailing = include_rest[include_end + 1..].trim();
    }

    if let Some(rest) = trailing.strip_prefix("nulls_not_distinct")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        if !index.unique {
            return Err(format!(
                "nulls_not_distinct requires a unique index: {}",
                index.name
            ));
        }
        index.nulls_not_distinct = true;
        trailing = rest.trim();
    }
    // `with (...)` follows `nulls_not_distinct`, as in PostgreSQL's index syntax.
    if let Some(with_rest) = trailing.strip_prefix("with ") {
        let with_rest = with_rest.trim_start();
        if !with_rest.starts_with('(') {
            return Err("index with clause requires a parameter list".to_string());
        }
        let with_end = find_matching_paren(with_rest, 0).ok_or("Missing ) in index with")?;
        let params = split_top_level_csv(&with_rest[1..with_end])?;
        if params.is_empty() {
            return Err("index with parameters are required".to_string());
        }
        for param in &params {
            let valid = param.split_once('=').is_some_and(|(key, value)| {
                is_native_identifier(key.trim()) && !value.trim().is_empty()
            });
            if !valid {
                return Err(format!("invalid index storage parameter '{}'", param));
            }
        }
        index.storage_params = params
            .iter()
            .map(|param| {
                let (key, value) = param.split_once('=').unwrap_or((param, ""));
                format!("{}={}", key.trim(), value.trim())
            })
            .collect();
        trailing = with_rest[with_end + 1..].trim();
    }

    if let Some(pred) = trailing.strip_prefix("where ") {
        let pred = pred.trim();
        if pred.is_empty() {
            return Err("index where clause is empty".to_string());
        }
        index.where_clause = Some(CheckExpr::Sql(pred.to_string()));
    } else if !trailing.is_empty() {
        return Err("trailing content after index definition".to_string());
    }

    Ok(index)
}

fn split_top_level_csv(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                if chars.peek().is_some_and(|next| *next == q) {
                    cur.push(ch);
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }

        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                if depth == 0 {
                    return Err("unbalanced parentheses in index columns".to_string());
                }
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                let piece = cur.trim();
                if piece.is_empty() {
                    return Err("empty index column or expression".to_string());
                }
                out.push(piece.to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }

    if quote.is_some() {
        return Err("unterminated quote in index columns".to_string());
    }
    if depth != 0 {
        return Err("unbalanced parentheses in index columns".to_string());
    }
    let tail = cur.trim();
    if tail.is_empty() {
        if !s.trim().is_empty() {
            return Err("empty index column or expression".to_string());
        }
    } else {
        out.push(tail.to_string());
    }
    Ok(out)
}

/// Parse a rename hint.
fn parse_rename(line: &str) -> Result<MigrationHint, String> {
    // rename users.username -> users.name
    let rest = line
        .strip_prefix("rename ")
        .ok_or("Expected 'rename' prefix")?;
    let (from, to) = rest
        .split_once("->")
        .ok_or_else(|| format!("Invalid rename: {}", line))?;
    let from = from.trim();
    let to = to.trim();
    if from.is_empty() || to.is_empty() {
        return Err(format!(
            "rename requires non-empty source and target: {}",
            line
        ));
    }

    Ok(MigrationHint::Rename {
        from: from.to_string(),
        to: to.to_string(),
    })
}

/// Parse a transform hint.
fn parse_transform(line: &str) -> Result<MigrationHint, String> {
    // transform age * 12 -> age_months
    let rest = line
        .strip_prefix("transform ")
        .ok_or("Expected 'transform' prefix")?;
    let (expression, target) = rest
        .split_once("->")
        .ok_or_else(|| format!("Invalid transform: {}", line))?;
    let expression = expression.trim();
    let target = target.trim();
    if expression.is_empty() || target.is_empty() {
        return Err(format!(
            "transform requires non-empty expression and target: {}",
            line
        ));
    }

    Ok(MigrationHint::Transform {
        expression: expression.to_string(),
        target: target.to_string(),
    })
}

/// Parse a drop hint.
fn parse_drop(line: &str) -> Result<MigrationHint, String> {
    // drop temp_table confirm
    let rest = line.strip_prefix("drop ").ok_or("Expected 'drop' prefix")?;
    let confirmed = rest.ends_with(" confirm");
    let target = if confirmed {
        rest.strip_suffix(" confirm")
            .ok_or("Expected 'confirm' suffix")?
            .trim()
            .to_string()
    } else {
        rest.trim().to_string()
    };
    if target.is_empty() {
        return Err("drop requires a target".to_string());
    }

    Ok(MigrationHint::Drop { target, confirmed })
}

/// Parse an extension definition.
/// Syntax: `extension "uuid-ossp"` or `extension pgcrypto`
///         `extension "uuid-ossp" schema public version "1.1"`
fn parse_extension(line: &str) -> Result<Extension, String> {
    let rest = line
        .strip_prefix("extension ")
        .ok_or("Expected 'extension' prefix")?
        .trim();
    let parts = split_extension_tokens(rest)?;

    if parts.is_empty() {
        return Err("extension requires a name".to_string());
    }

    let mut ext = Extension::new(&parts[0]);
    let mut i = 1;
    let mut seen_options = HashSet::new();
    while i < parts.len() {
        match parts[i].as_str() {
            "schema" if i + 1 < parts.len() => {
                if !seen_options.insert("schema") {
                    return Err("duplicate extension option: schema".to_string());
                }
                ext = ext.schema(&parts[i + 1]);
                i += 2;
            }
            "version" if i + 1 < parts.len() => {
                if !seen_options.insert("version") {
                    return Err("duplicate extension option: version".to_string());
                }
                ext = ext.version(&parts[i + 1]);
                i += 2;
            }
            _ => return Err(format!("Unknown extension option: {}", parts[i])),
        }
    }

    Ok(ext)
}

fn split_extension_tokens(rest: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = rest.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '"' if in_quotes => {
                if chars.peek().is_some_and(|next| *next == '"') {
                    current.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            }
            '"' => in_quotes = true,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if in_quotes {
        return Err("unterminated quoted extension token".to_string());
    }
    if !current.is_empty() {
        parts.push(current);
    }

    Ok(parts)
}

/// Parse a comment definition.
/// Syntax: `comment on users "User accounts table"`
///         `comment on users.email "Primary contact email"`
fn parse_comment(line: &str) -> Result<Comment, String> {
    let rest = line
        .strip_prefix("comment on ")
        .ok_or_else(|| "comment must use 'comment on <target> \"text\"'".to_string())?
        .trim();

    let quote_start = rest
        .find('"')
        .ok_or_else(|| "comment text must be quoted".to_string())?;
    let target_str = rest[..quote_start].trim();
    if target_str.is_empty() {
        return Err("comment target is required".to_string());
    }
    let text = parse_comment_text(&rest[quote_start..])?;

    if is_comment_raw_target(target_str) {
        Ok(Comment::on_raw(target_str, text))
    } else if target_str.contains('.') {
        let (table, column) = target_str
            .rsplit_once('.')
            .ok_or_else(|| "invalid comment target".to_string())?;
        let table = table.trim();
        let column = column.trim();
        if table.is_empty() || column.is_empty() {
            return Err("invalid comment target".to_string());
        }
        if !is_native_table_ref(table) || !is_native_identifier(column) {
            return Err("invalid comment target".to_string());
        }
        Ok(Comment::on_column(table, column, text))
    } else {
        if !is_native_table_ref(target_str) {
            return Err("invalid comment target".to_string());
        }
        Ok(Comment::on_table(target_str, text))
    }
}

fn parse_comment_text(raw: &str) -> Result<String, String> {
    let mut chars = raw.char_indices().peekable();
    match chars.next() {
        Some((_, '"')) => {}
        _ => return Err("comment text must be quoted".to_string()),
    }

    let mut text = String::new();
    while let Some((idx, ch)) = chars.next() {
        if ch == '"' {
            if chars.peek().is_some_and(|(_, next)| *next == '"') {
                text.push('"');
                chars.next();
                continue;
            }

            let after = idx + ch.len_utf8();
            if !raw[after..].trim().is_empty() {
                if raw[after..].contains('"') {
