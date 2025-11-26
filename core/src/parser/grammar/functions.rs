//! Function and aggregate parsing.
//!
//! Handles parsing of:
//! - Function calls: name(arg1, arg2)
//! - Aggregates: COUNT, SUM, AVG, MIN, MAX
//! - FILTER (WHERE ...) clause for aggregates
//! - COUNT(DISTINCT col) syntax

use super::base::{parse_identifier, parse_operator, parse_value};
use super::expressions::parse_expression;
use crate::ast::*;
use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::{tag, tag_no_case},
    character::complete::{char, multispace0, multispace1},
    combinator::{map, opt, peek},
    multi::{separated_list0, separated_list1},
    sequence::preceded,
};

/// Parse function call or aggregate: name(arg1, arg2)
pub fn parse_function_or_aggregate(input: &str) -> IResult<&str, Expr> {
    let call_start = input;
    // Identifier followed by (
    let (input, name) = parse_identifier(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = char('(').parse(input)?;
    let (input, _) = multispace0(input)?;

    let (input, has_distinct) = opt((tag_no_case("distinct"), multispace1)).parse(input)?;
    let distinct = has_distinct.is_some();

    let args_start = input;
    let (input, args) =
        separated_list0((multispace0, char(','), multispace0), parse_call_arg).parse(input)?;
    let has_call_syntax = args
        .iter()
        .any(|arg| matches!(arg, Expr::FunctionArg { .. }));
    if has_call_syntax
        && (validate_function_args(&args).is_err()
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "count" | "sum" | "avg" | "min" | "max"
            ))
    {
        return Err(nom::Err::Failure(nom::error::Error::new(
            args_start,
            nom::error::ErrorKind::Verify,
        )));
    }

    let (input, _) = multispace0(input)?;
    // Aggregate-local ORDER BY: array_agg(x order by y)
    let (input, order_by) = opt(parse_aggregate_order_by).parse(input)?;
    let order_by = order_by.unwrap_or_default();
    let (input, _) = multispace0(input)?;
    let (input, _) = char(')').parse(input)?;
    let (input, _) = multispace0(input)?;

    // Ordered-set aggregates: percentile_cont(0.5) within group (order by x)
    let (input, within_group) = opt(parse_within_group).parse(input)?;
    let within_group = within_group.unwrap_or_default();
    let (input, _) = multispace0(input)?;

    let (input, filter_clause) = opt(parse_filter_clause).parse(input)?;

    let (input, _) = multispace0(input)?;
    if let Ok((remaining, _)) = tag_no_case::<_, _, nom::error::Error<&str>>("over").parse(input) {
        // PostgreSQL has no DISTINCT for window functions, and Expr::Window
        // has no slot for it: reject instead of returning duplicates.
        if distinct {
            return Err(unkept_aggregate_modifier(call_start));
        }
        // Expr::Window has no aggregate ORDER BY / WITHIN GROUP slot either
        // (PostgreSQL rejects both on window calls).
        if !order_by.is_empty() || !within_group.is_empty() {
            return Err(unkept_aggregate_modifier(call_start));
        }
        let (remaining, _) = multispace0(remaining)?;
        let (remaining, _) = char('(').parse(remaining)?;
        let (remaining, _) = multispace0(remaining)?;

        let (remaining, partition) = opt(parse_partition_by).parse(remaining)?;
        let partition = partition.unwrap_or_default();
        let (remaining, _) = multispace0(remaining)?;

        let (remaining, order) = opt(parse_window_order_by).parse(remaining)?;
        let order = order.unwrap_or_default();
        let (remaining, _) = multispace0(remaining)?;

        // Parse optional window frame: ROWS/RANGE BETWEEN ... AND ...
        let (remaining, frame) = opt(parse_window_frame).parse(remaining)?;
        let (remaining, _) = multispace0(remaining)?;

        // Close the OVER clause
        let (remaining, _) = char(')').parse(remaining)?;
        let (remaining, _) = multispace0(remaining)?;

        // Optional alias for window function
        let (remaining, alias) = opt(preceded(
            (multispace0, tag_no_case("as"), multispace1),
            parse_identifier,
        ))
        .parse(remaining)?;
        let alias_str = alias
            .map(|s| s.to_string())
            .unwrap_or_else(|| name.to_string());

        // args are already Vec<Expr> from parse_function_arg - use directly (native AST)
        return Ok((
            remaining,
            Expr::Window {
                name: alias_str,
                func: name.to_string(),
                params: args, // Pass Expr args directly for native AST
                filter: filter_clause,
                partition,
                order,
                frame,
            },
        ));
    }

    // Optional alias: AS alias_name or just alias_name (after space)
    let (input, alias) = opt(preceded(
        (multispace0, tag_no_case("as"), multispace1),
        parse_identifier,
    ))
    .parse(input)?;
    let alias = alias.map(|s| s.to_string());

    let name_lower = name.to_lowercase();
    let always_aggregate = matches!(name_lower.as_str(), "count" | "sum" | "avg" | "min" | "max");
    let has_modifier =
        distinct || filter_clause.is_some() || !order_by.is_empty() || !within_group.is_empty();
    if !always_aggregate && !has_modifier {
        return Ok((
            input,
            Expr::FunctionCall {
                name: name.to_string(),
                args,
                alias,
            },
        ));
    }

    // Expr::FunctionCall has no DISTINCT/FILTER/ORDER BY/WITHIN GROUP slot:
    // a modifier on a function Expr::Aggregate does not model is rejected
    // rather than run without it.
    let Some(func) = AggregateFunc::from_sql_name(&name_lower) else {
        return Err(unkept_aggregate_modifier(call_start));
    };

    // One plain column (or `*`) stays in `col`, the shape callers and
    // policies already read; any other argument list goes to `args`.
    let (col, args) = match args.as_slice() {
        [] if always_aggregate => ("*".to_string(), Vec::new()),
        [Expr::Star] => ("*".to_string(), Vec::new()),
        [Expr::Named(column)] => (column.clone(), Vec::new()),
        _ => (String::new(), args),
    };
    if check_aggregate_shape(func, &col, distinct, &args, &order_by, &within_group).is_err() {
        return Err(unkept_aggregate_modifier(call_start));
    }

    Ok((
        input,
        Expr::Aggregate {
            col,
            func,
            distinct,
            filter: filter_clause,
            alias,
            args,
            order_by,
            within_group,
        },
    ))
}

/// Hard parse failure for a call whose DISTINCT, FILTER or arguments no AST
/// node can keep; `Failure` stops `alt` from re-reading it another way.
fn unkept_aggregate_modifier(call_start: &str) -> nom::Err<nom::error::Error<&str>> {
    nom::Err::Failure(nom::error::Error::new(
        call_start,
        nom::error::ErrorKind::Verify,
    ))
}

/// Aggregate-local `order by key [asc|desc] [nulls first|last], ...`.
fn parse_aggregate_order_by(input: &str) -> IResult<&str, Vec<Cage>> {
    let (input, _) = tag_no_case("order").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, _) = tag_no_case("by").parse(input)?;
    let (input, _) = multispace1(input)?;
    separated_list1(
        (multispace0, char(','), multispace0),
        parse_aggregate_sort_item,
    )
    .parse(input)
}

/// `within group (order by ...)` of an ordered-set aggregate.
fn parse_within_group(input: &str) -> IResult<&str, Vec<Cage>> {
    let (input, _) = tag_no_case("within").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, _) = tag_no_case("group").parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = char('(').parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, keys) = parse_aggregate_order_by(input)?;
