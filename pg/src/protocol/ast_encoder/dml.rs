//! DML (Data Manipulation Language) encoders.
//!
//! SELECT, INSERT, UPDATE, DELETE, EXPORT, and CTE statements.

use bytes::BytesMut;
use qail_core::ast::write_payload::{
    check_insert_shape, check_update_shape, insert_columns, insert_values,
    is_positional_placeholder, update_assignments,
};
use qail_core::ast::{
    Action, CTEDef, CageKind, ColumnGeneration, Condition, ConflictAction, Constraint,
    CteMaterialization, CteSearchOrder, Expr, FromSource, GroupByClause, GroupByMode, JoinKind,
    LockMode, LogicalOp, Merge, MergeAction, MergeMatchKind, MergeSource, Operator, OverridingKind,
    Qail, SampleMethod, SortOrder, Value,
};
use qail_core::transpiler::escape_identifier;
use std::collections::HashSet;

use super::helpers::write_usize;
use super::values::{
    OperandMode, encode_call_args_with_params, encode_columns_with_params, encode_condition,
    encode_conditions, encode_expr, encode_expr_with_params, encode_ref_expr, encode_value,
};

const MAX_IDENT_LEN: usize = 63;

fn invalid_identifier(field: &str, value: &str, reason: &str) -> crate::protocol::EncodeError {
    let preview: String = value.chars().take(64).collect();
    crate::protocol::EncodeError::InvalidAst(format!(
        "unsafe identifier in {field}: `{preview}` ({reason})"
    ))
}

fn validate_ident_atom(field: &str, value: &str) -> Result<(), crate::protocol::EncodeError> {
    if value.is_empty() {
        return Err(invalid_identifier(field, value, "empty identifier"));
    }
    if value.as_bytes().contains(&0) {
        return Err(crate::protocol::EncodeError::NullByte);
    }
    if value.len() > MAX_IDENT_LEN {
        return Err(invalid_identifier(field, value, "identifier is too long"));
    }
    // Unicode letters/digits are valid PostgreSQL identifier characters and
    // escape_identifier leaves them unquoted. Quotes, spaces, dots, and other
    // punctuation stay rejected: atoms carry no quoting of their own yet.
    if !value.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return Err(invalid_identifier(
            field,
            value,
            "expected only letters, digits, and underscores",
        ));
    }
    Ok(())
}

fn validate_qualified_ident(
    field: &str,
    value: &str,
    allow_star: bool,
) -> Result<(), crate::protocol::EncodeError> {
    if allow_star && value == "*" {
        return Ok(());
    }

    let mut parts = value.split('.').peekable();
    if parts.peek().is_none() {
        return Err(invalid_identifier(field, value, "empty identifier"));
    }

    while let Some(part) = parts.next() {
        if allow_star && part == "*" && parts.peek().is_none() {
            continue;
        }
        validate_ident_atom(field, part)?;
    }

    Ok(())
}

fn validate_table_ref(field: &str, value: &str) -> Result<(), crate::protocol::EncodeError> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    match parts.as_slice() {
        [table] => validate_qualified_ident(field, table, false),
        [table, alias] => {
            validate_qualified_ident(field, table, false)?;
            validate_ident_atom(&format!("{field}.alias"), alias)
        }
        [table, as_kw, alias] if as_kw.eq_ignore_ascii_case("AS") => {
            validate_qualified_ident(field, table, false)?;
            validate_ident_atom(&format!("{field}.alias"), alias)
        }
        _ => Err(invalid_identifier(
            field,
            value,
            "expected `table`, `schema.table`, or `table alias`",
        )),
    }
}

fn push_identifier_ref(buf: &mut BytesMut, ident: &str, allow_star: bool) {
    if allow_star && ident == "*" {
        buf.extend_from_slice(b"*");
    } else {
        buf.extend_from_slice(escape_identifier(ident).as_bytes());
    }
}

fn push_table_ref(buf: &mut BytesMut, value: &str) {
    let parts: Vec<&str> = value.split_whitespace().collect();
    match parts.as_slice() {
        [table] => push_identifier_ref(buf, table, false),
        [table, alias] => {
            push_identifier_ref(buf, table, false);
            buf.extend_from_slice(b" ");
            push_identifier_ref(buf, alias, false);
        }
        [table, as_kw, alias] if as_kw.eq_ignore_ascii_case("AS") => {
            push_identifier_ref(buf, table, false);
            buf.extend_from_slice(b" AS ");
            push_identifier_ref(buf, alias, false);
        }
        _ => push_identifier_ref(buf, value, false),
    }
}

fn validate_sql_type_fragment(
    field: &str,
    value: &str,
) -> Result<(), crate::protocol::EncodeError> {
    if value.is_empty() || value.as_bytes().contains(&0) {
        return Err(invalid_identifier(field, value, "invalid SQL type"));
    }
    if value.contains(';')
        || value.contains('\'')
        || value.contains('"')
        || value.contains("--")
        || value.contains("/*")
        || value.contains("*/")
    {
        return Err(invalid_identifier(
            field,
            value,
            "SQL type contains statement or comment delimiters",
        ));
    }
    if !value.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'.' | b' ' | b'(' | b')' | b',' | b'[' | b']' | b'%' | b'+' | b'-'
            )
    }) {
        return Err(invalid_identifier(
            field,
            value,
            "SQL type contains unsafe characters",
        ));
    }
    Ok(())
}

fn contains_unquoted_statement_delimiter(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0 {
            return true;
        }

        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }

        if in_double {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b';' => return true,
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => return true,
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => return true,
            _ => {}
        }
        i += 1;
    }

    false
}

fn validate_sql_expr_fragment(
    field: &str,
    value: &str,
) -> Result<(), crate::protocol::EncodeError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || contains_unquoted_statement_delimiter(trimmed) {
        return Err(crate::protocol::EncodeError::InvalidAst(format!(
            "invalid SQL expression fragment in {field}: {trimmed:?}"
        )));
    }
    Ok(())
}

fn validate_comment_fragment(field: &str, value: &str) -> Result<(), crate::protocol::EncodeError> {
    if value.as_bytes().contains(&0)
        || value.contains('"')
        || value.contains(';')
        || value.contains("--")
        || value.contains("/*")
        || value.contains("*/")
    {
        return Err(crate::protocol::EncodeError::InvalidAst(format!(
            "invalid column comment fragment in {field}: {value:?}"
        )));
    }
    Ok(())
}

fn validate_def_constraint(
    field: &str,
    constraint: &Constraint,
) -> Result<(), crate::protocol::EncodeError> {
    match constraint {
        Constraint::PrimaryKey | Constraint::Unique | Constraint::Nullable => Ok(()),
        Constraint::Default(value) => {
            validate_sql_expr_fragment(&format!("{field}.default"), value)
        }
        Constraint::Check(values) => {
            validate_sql_expr_fragment(&format!("{field}.check"), &values.join(", "))
        }
        Constraint::References(target) => {
            validate_sql_expr_fragment(&format!("{field}.references"), target)
        }
        Constraint::Generated(ColumnGeneration::Stored(expr))
            if expr == "identity" || expr == "identity_by_default" =>
        {
            Ok(())
        }
        Constraint::Generated(ColumnGeneration::Stored(expr))
        | Constraint::Generated(ColumnGeneration::Virtual(expr)) => {
            validate_sql_expr_fragment(&format!("{field}.generated"), expr)
        }
        Constraint::Generated(ColumnGeneration::Identity { .. }) => Ok(()),
        Constraint::Collate(name) => qail_core::transpiler::ddl::collate_clause_sql(name)
            .map(|_| ())
            .map_err(crate::protocol::EncodeError::InvalidAst),
        Constraint::Comment(value) => validate_comment_fragment(&format!("{field}.comment"), value),
    }
}

fn validate_write_column_expr(
    field: &str,
    expr: &Expr,
) -> Result<String, crate::protocol::EncodeError> {
    let Expr::Named(name) = expr else {
        return Err(crate::protocol::EncodeError::InvalidAst(format!(
            "{field} must be a simple column identifier"
        )));
    };
    validate_ident_atom(field, name)?;
    Ok(name.to_ascii_lowercase())
}

/// UPDATE SET target: a column, optionally followed by `[index]` subscripts
/// and `.field` selections. PostgreSQL forbids a table qualifier and
/// parentheses here, so the read-side expression encoding does not apply.
/// Returns the uniqueness key (the lowercased target text).
fn validate_update_target(
    field: &str,
    expr: &Expr,
) -> Result<String, crate::protocol::EncodeError> {
    let target_error = || {
        crate::protocol::EncodeError::InvalidAst(format!(
            "{field} must be a column with optional [integer or column] subscripts \
             and .field selections"
        ))
    };
    match expr {
        Expr::Named(name) => {
            validate_ident_atom(field, name)?;
            Ok(name.to_ascii_lowercase())
        }
        Expr::Subscript {
            expr,
            index,
            alias: None,
        } => {
            let base = validate_update_target(field, expr)?;
            let index = match index.as_ref() {
                Expr::Literal(Value::Int(n)) => n.to_string(),
                Expr::Named(column) => {
                    validate_qualified_ident(&format!("{field}.index"), column, false)?;
                    column.to_ascii_lowercase()
                }
                _ => return Err(target_error()),
            };
            Ok(format!("{base}[{index}]"))
        }
        Expr::FieldAccess {
            expr,
            field: name,
            alias: None,
        } => {
            let base = validate_update_target(field, expr)?;
            validate_ident_atom(&format!("{field}.field"), name)?;
            Ok(format!("{base}.{}", name.to_ascii_lowercase()))
        }
        _ => Err(target_error()),
    }
}

fn encode_update_target(expr: &Expr, buf: &mut BytesMut) {
    match expr {
        Expr::Subscript { expr, index, .. } => {
            encode_update_target(expr, buf);
            buf.extend_from_slice(b"[");
            match index.as_ref() {
                Expr::Literal(Value::Int(n)) => buf.extend_from_slice(n.to_string().as_bytes()),
                Expr::Named(column) => push_identifier_ref(buf, column, false),
                _ => {}
            }
            buf.extend_from_slice(b"]");
        }
        Expr::FieldAccess { expr, field, .. } => {
            encode_update_target(expr, buf);
            buf.extend_from_slice(b".");
            push_identifier_ref(buf, field, false);
        }
        Expr::Named(name) => push_identifier_ref(buf, name, false),
        _ => {}
    }
}

fn validate_insert_shape(cmd: &Qail) -> Result<(), crate::protocol::EncodeError> {
    check_insert_shape(
        cmd,
        validate_write_column_expr,
        crate::protocol::EncodeError::InvalidAst,
    )?;
    validate_on_conflict_shape(cmd)?;
    Ok(())
}

fn validate_update_shape(cmd: &Qail) -> Result<(), crate::protocol::EncodeError> {
    // Targets may carry `[index]` / `.field` selections (`validate_update_target`);
    // a plain column folds exactly as `validate_write_column_expr` does.
    check_update_shape(
        cmd,
        validate_update_target,
        crate::protocol::EncodeError::InvalidAst,
    )
}

fn validate_select_shape(cmd: &Qail) -> Result<(), crate::protocol::EncodeError> {
    for cage in &cmd.cages {
        match cage.kind {
            CageKind::Payload if !cage.conditions.is_empty() => {
                return Err(crate::protocol::EncodeError::InvalidAst(
                    "SELECT cannot contain payload assignments".to_string(),
                ));
            }
            CageKind::Qualify if !cage.conditions.is_empty() => {
                return Err(crate::protocol::EncodeError::InvalidAst(
                    "QUALIFY is not supported by PostgreSQL".to_string(),
                ));
            }
            _ => {}
        }
    }

    Ok(())
}

fn validate_on_conflict_shape(cmd: &Qail) -> Result<(), crate::protocol::EncodeError> {
    let Some(on_conflict) = &cmd.on_conflict else {
        return Ok(());
    };

    let mut conflict_targets = HashSet::new();
    for column in &on_conflict.columns {
        validate_ident_atom("on_conflict.column", column)?;
        if !conflict_targets.insert(column.to_ascii_lowercase()) {
            return Err(crate::protocol::EncodeError::InvalidAst(format!(
                "ON CONFLICT target column appears more than once: {column}"
            )));
        }
    }
    if let Some(constraint) = &on_conflict.constraint {
        validate_ident_atom("on_conflict.constraint", constraint)?;
        if !on_conflict.columns.is_empty() {
            return Err(crate::protocol::EncodeError::InvalidAst(
                "ON CONFLICT target cannot combine columns with ON CONSTRAINT".to_string(),
            ));
        }
    }

    if let ConflictAction::DoUpdate { assignments } = &on_conflict.action {
        cmd.validate_conflict_update_scope()
