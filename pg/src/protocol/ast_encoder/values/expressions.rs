//! Value and expression encoding.
//!
//! Functions for encoding Expr, Value, Operator, and conditions to wire format.

use bytes::BytesMut;
use qail_core::ast::{
    CageKind, Condition, Constraint, Expr, JsonPathSegment, ModKind, Operator, SortOrder, Value,
    WindowFrame,
};
use qail_core::ast::{aggregate_sort_key, check_aggregate_shape, sort_order_sql};
use qail_core::transpiler::escape_identifier;

use super::super::helpers::{NUMERIC_VALUES, i64_to_bytes, write_param_placeholder};

fn reject_non_finite_f64(label: &str, value: f64) -> Result<(), crate::protocol::EncodeError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(crate::protocol::EncodeError::InvalidAst(format!(
            "{label} must be finite, got {value}"
        )))
    }
}

fn reject_non_finite_f32(label: &str, value: f32) -> Result<(), crate::protocol::EncodeError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(crate::protocol::EncodeError::InvalidAst(format!(
            "{label} must be finite, got {value}"
        )))
    }
}

fn push_identifier_ref(buf: &mut BytesMut, ident: &str, allow_star: bool) {
    if allow_star && ident == "*" {
        buf.extend_from_slice(b"*");
    } else {
        buf.extend_from_slice(escape_identifier(ident).as_bytes());
    }
}

fn encode_text_search_vector(
    expr: &Expr,
    buf: &mut BytesMut,
) -> Result<(), crate::protocol::EncodeError> {
    super::super::dml::validate_text_search_columns("text search column", expr)?;

    let Expr::Named(columns) = expr else {
        return Err(crate::protocol::EncodeError::InvalidAst(
            "text search left side must be a comma-separated identifier list".to_string(),
        ));
    };

    for (i, raw_column) in columns.split(',').enumerate() {
        if i > 0 {
            buf.extend_from_slice(b" || ' ' || ");
        }
        buf.extend_from_slice(b"coalesce(");
        push_identifier_ref(buf, raw_column.trim(), false);
        buf.extend_from_slice(b",'')");
    }

    Ok(())
}

fn encode_json_path_segment(
    key: &str,
    buf: &mut BytesMut,
) -> Result<(), crate::protocol::EncodeError> {
    if key.as_bytes().contains(&0) {
        return Err(crate::protocol::EncodeError::NullByte);
    }

    if key.contains('\'') {
        buf.extend_from_slice(key.replace('\'', "''").as_bytes());
    } else {
        buf.extend_from_slice(key.as_bytes());
    }

    Ok(())
}

/// Encode column list with shared params (for subquery param sharing).
pub fn encode_columns_with_params(
    columns: &[Expr],
    buf: &mut BytesMut,
    params: Option<&mut Vec<Option<Vec<u8>>>>,
) -> Result<(), crate::protocol::EncodeError> {
    for column in columns {
        super::super::dml::validate_expr_ref("columns", column)?;
    }

    if columns.is_empty() {
        buf.extend_from_slice(b"*");
        return Ok(());
    }

    // We need to reborrow params for each iteration
    let mut params_opt = params;
    for (i, col) in columns.iter().enumerate() {
        if i > 0 {
            buf.extend_from_slice(b", ");
        }
        encode_projection_expr(col, buf, params_opt.as_deref_mut())?;
    }
    Ok(())
}

/// Encode a single column expression (supports complex expressions).
#[cfg(test)]
pub fn encode_column_expr(
    col: &Expr,
    buf: &mut BytesMut,
) -> Result<(), crate::protocol::EncodeError> {
    super::super::dml::validate_expr_ref("column", col)?;
    encode_projection_expr(col, buf, None)
}

fn encode_projection_expr(
    expr: &Expr,
    buf: &mut BytesMut,
    params: Option<&mut Vec<Option<Vec<u8>>>>,
) -> Result<(), crate::protocol::EncodeError> {
    encode_column_expr_inner(expr, buf, params)?;
    // An alias labels a result column; it is not part of the operand syntax.
    let alias = match expr {
        Expr::Aliased { alias, .. } => Some(alias.as_str()),
        Expr::Aggregate { alias, .. }
        | Expr::FunctionCall { alias, .. }
        | Expr::Cast { alias, .. }
        | Expr::Binary { alias, .. }
        | Expr::Case { alias, .. }
        | Expr::SpecialFunction { alias, .. }
        | Expr::JsonAccess { alias, .. }
        | Expr::ArrayConstructor { alias, .. }
        | Expr::RowConstructor { alias, .. }
        | Expr::Subscript { alias, .. }
        | Expr::ArraySlice { alias, .. }
        | Expr::Collate { alias, .. }
        | Expr::FieldAccess { alias, .. }
        | Expr::Subquery { alias, .. }
        | Expr::Exists { alias, .. } => alias.as_deref(),
        Expr::Window { name, .. } if !name.is_empty() => Some(name.as_str()),
        _ => None,
    };
    if let Some(alias) = alias {
        buf.extend_from_slice(b" AS ");
        push_identifier_ref(buf, alias, false);
    }
    Ok(())
}

/// Call arguments, each `[VARIADIC ][name => ]value`. Callers validate the
/// list with `validate_function_args` first (via `validate_expr_ref`).
fn encode_call_args(
    args: &[Expr],
    buf: &mut BytesMut,
    mut params: Option<&mut Vec<Option<Vec<u8>>>>,
) -> Result<(), crate::protocol::EncodeError> {
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            buf.extend_from_slice(b", ");
        }
        match arg {
            Expr::FunctionArg {
                name,
                variadic,
                value,
            } => {
                if *variadic {
                    buf.extend_from_slice(b"VARIADIC ");
                }
                if let Some(name) = name {
                    push_identifier_ref(buf, name, false);
                    buf.extend_from_slice(b" => ");
                }
                encode_column_expr_inner(value, buf, params.as_deref_mut())?;
            }
            other => encode_column_expr_inner(other, buf, params.as_deref_mut())?,
        }
    }
    Ok(())
}

/// Encode already-validated call arguments sharing the caller's parameters.
pub fn encode_call_args_with_params(
    args: &[Expr],
    buf: &mut BytesMut,
    params: &mut Vec<Option<Vec<u8>>>,
) -> Result<(), crate::protocol::EncodeError> {
    encode_call_args(args, buf, Some(params))
}

/// Encode an operand expression with optional shared params, without output aliases.
///
/// When `params` is `Some`, subqueries share the outer query's parameter
/// buffer so that `$1, $2, ...` numbering is continuous.
fn encode_column_expr_inner(
    col: &Expr,
    buf: &mut BytesMut,
    mut params: Option<&mut Vec<Option<Vec<u8>>>>,
) -> Result<(), crate::protocol::EncodeError> {
    match col {
        Expr::Star => buf.extend_from_slice(b"*"),
        Expr::Named(name) => push_identifier_ref(buf, name, true),
        Expr::Aliased { name, .. } => {
            push_identifier_ref(buf, name, true);
        }
        Expr::Aggregate {
            col,
            func,
            distinct,
            filter,
            args,
            order_by,
            within_group,
            ..
        } => {
            check_aggregate_shape(*func, col, *distinct, args, order_by, within_group)
                .map_err(crate::protocol::EncodeError::InvalidAst)?;
            buf.extend_from_slice(func.to_string().as_bytes());
            buf.extend_from_slice(b"(");
            if *distinct {
                buf.extend_from_slice(b"DISTINCT ");
            }
            if args.is_empty() {
                // Empty only for MODE(), which has no direct argument.
                if !col.is_empty() {
                    push_identifier_ref(buf, col, true);
                }
            } else {
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        buf.extend_from_slice(b", ");
                    }
                    encode_column_expr_inner(arg, buf, params.as_deref_mut())?;
                }
            }
            if !order_by.is_empty() {
                buf.extend_from_slice(b" ORDER BY ");
                encode_aggregate_sort_keys(order_by, buf, params.as_deref_mut())?;
            }
            buf.extend_from_slice(b")");
            if !within_group.is_empty() {
                buf.extend_from_slice(b" WITHIN GROUP (ORDER BY ");
