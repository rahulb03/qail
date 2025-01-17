//! Expression parsing coordinator.
//!
//! This module provides the main entry point for parsing SQL expressions
//! and coordinates parsing by importing from specialized submodules:
//! - `binary_ops`: Binary operator chains (+, -, *, /, ||)
//! - `functions`: Function calls and aggregates (COUNT, SUM, FILTER)
//! - `case_when`: CASE WHEN expressions
//! - `special_funcs`: SUBSTRING, EXTRACT, TRIM with keyword syntax

use super::base::{parse_identifier, parse_value};
use crate::ast::*;
use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::{tag, tag_no_case},
    character::complete::multispace0,
    combinator::{map, opt},
    sequence::{delimited, preceded},
};

// Re-export from submodules for internal use
pub use super::binary_ops::{parse_additive_expr, parse_concat_expr, parse_multiplicative_expr};
pub use super::case_when::parse_case;
pub use super::functions::{parse_function_arg, parse_function_or_aggregate};
pub use super::special_funcs::parse_special_function;

pub(super) fn value_to_expr(value: Value) -> Expr {
    match value {
        Value::Expr(expr) => *expr,
        Value::Column(column) => Expr::Named(column),
        Value::Subquery(query) => Expr::Subquery { query, alias: None },
        value => Expr::Literal(value),
    }
}

/// Parse a general expression.
/// Handles binary operators with precedence:
/// - Low: || (concat)  
/// - Medium: + -
/// - High: * / %
pub fn parse_expression(input: &str) -> IResult<&str, Expr> {
    parse_concat_expr(input)
}

/// Parse an expression with optional AS alias
/// e.g., `column`, `CASE...END AS name`, `func(...) AS alias`
pub fn parse_expression_with_alias(input: &str) -> IResult<&str, Expr> {
    let (input, expr) = parse_expression(input)?;
    let (input, _) = multispace0(input)?;

    if let Ok((remaining, _)) = tag_no_case::<_, _, nom::error::Error<&str>>("as").parse(input) {
        let (remaining, _) = nom::character::complete::multispace1(remaining)?;
        let (remaining, alias) = parse_identifier(remaining)?;
        return Ok((remaining, alias_or_fail(input, expr, alias)?));
    }

    Ok((input, expr))
}

/// Attach `alias`, or fail hard when the expression has no alias slot:
/// dropping the alias would silently rename the output column.
pub(super) fn alias_or_fail<'a>(
    at: &'a str,
    mut expr: Expr,
    alias: &str,
) -> Result<Expr, nom::Err<nom::error::Error<&'a str>>> {
    // `expr as a as b`: the second alias would replace the first.
    if expr.alias_name().is_some() || !expr.set_alias(alias) {
        return Err(hard_failure(at));
    }
    Ok(expr)
}

fn hard_failure(at: &str) -> nom::Err<nom::error::Error<&str>> {
    nom::Err::Failure(nom::error::Error::new(at, nom::error::ErrorKind::Verify))
}

/// Parse identifier or JSON access or type cast.
/// JSON access: col->'key' or col->>'key' or chained col->'a'->0->>'b'
/// Subscript / slice: col[1], f(x)[1], col[1:3], col[:2]
/// Type cast: expr::type, expr::numeric(12,2), expr::double precision, expr::text[]
pub fn parse_json_or_ident(input: &str) -> IResult<&str, Expr> {
    let (input, atom) = parse_atom(input)?;
    let (mut input, atom) = parse_subscripts(input, atom)?;

    // For JSON access, we need the base column name
    let col_name = match &atom {
        Expr::Named(name) => Some(name.clone()),
        _ => None,
    };

    // Collect path segments for chained JSON access
    let mut path_segments: Vec<(JsonPathSegment, bool)> = Vec::new();

    loop {
        let (remaining, json_op) = opt(alt((tag("->>"), tag("->")))).parse(input)?;

        if let Some(op) = json_op {
            let (remaining, _) = multispace0(remaining)?;
            let (remaining, key_val) = parse_value(remaining)?;

            // A quoted operand is an object key even when it looks numeric.
            let path = match key_val {
                Value::String(s) => JsonPathSegment::Key(s),
                Value::Int(n) => JsonPathSegment::Index(n),
                other => JsonPathSegment::from_path_text(&other.to_string()),
            };

            path_segments.push((path, op == "->>"));
            input = remaining;
        } else {
            break;
        }
    }

    let mut expr = if !path_segments.is_empty() {
        if let Some(column) = col_name {
            Expr::JsonAccess {
                column,
                path_segments,
                alias: None,
            }
        } else {
            // JsonAccess only roots at a column; keeping `atom` would drop the path.
            return Err(hard_failure(input));
        }
    } else {
        atom
    };

    // Chained casts: x::numeric(12,2)::text
    while let (rest, Some(target_type)) = opt(preceded(tag("::"), parse_cast_type)).parse(input)? {
        expr = Expr::Cast {
            expr: Box::new(expr),
            target_type,
            alias: None,
        };
        input = rest;
    }
