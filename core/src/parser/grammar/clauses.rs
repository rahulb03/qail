use super::base::{parse_identifier, parse_operator, parse_value};
use super::expressions::parse_expression;
use crate::ast::*;
use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::tag_no_case,
    character::complete::{char, digit1, multispace0, multispace1},
    combinator::{map, map_res, opt, value},
    multi::{many0, separated_list0, separated_list1},
    sequence::{delimited, preceded},
};

type ConditionChain = (Condition, Vec<(LogicalOp, Condition)>);

/// Parse: fields id, name, email  OR  fields *
pub fn parse_fields_clause(input: &str) -> IResult<&str, Vec<Expr>> {
    let (input, _) = tag_no_case("fields").parse(input)?;
    let (input, _) = multispace1(input)?;

    alt((
        // Wildcard: *
        map(char('*'), |_| vec![Expr::Star]),
        parse_column_list,
    ))
    .parse(input)
}

/// Parse comma-separated column list, respecting parenthesis depth
/// (commas inside parens don't split columns)
pub fn parse_column_list(input: &str) -> IResult<&str, Vec<Expr>> {
    let mut columns = Vec::new();
    let mut current_input = input;

    loop {
        let (remaining, col) = parse_single_column(current_input)?;
        columns.push(col);
        current_input = remaining;

        // Skip whitespace
        let (remaining, _) = multispace0(current_input)?;

        if remaining.starts_with(',') {
            // Consume comma and whitespace
            let (remaining, _) = char(',')(remaining)?;
            let (remaining, _) = multispace0(remaining)?;
            current_input = remaining;
        } else {
            // No more columns
            current_input = remaining;
            break;
        }
    }

    if columns.is_empty() {
        Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::SeparatedList,
        )))
    } else {
        Ok((current_input, columns))
    }
}

/// Parse a single column with optional alias: name as display_name.
/// A leading `not` negates the whole column expression.
pub fn parse_single_column(input: &str) -> IResult<&str, Expr> {
    let (input, negated) = opt((tag_no_case("not"), multispace1)).parse(input)?;
    let (input, mut expr) = parse_expression(input)?;
    if negated.is_some() {
        expr = super::expressions::negate(expr);
    }
    let (input, _) = multispace0(input)?;

    let alias_start = input;
    let (input, alias) =
        opt(preceded((tag_no_case("as"), multispace1), parse_identifier)).parse(input)?;

    if let Some(a) = alias {
        expr = super::expressions::alias_or_fail(alias_start, expr, a)?;
    }

    Ok((input, expr))
}

/// Parse: where col = value and col2 = value2
pub fn parse_where_clause(input: &str) -> IResult<&str, Vec<Cage>> {
    let (input, _) = tag_no_case("where").parse(input)?;
    let (input, _) = multispace1(input)?;

    let chain_start = input;
    let (input, (first, rest)) = parse_condition_chain(input)?;

    let mut saw_and = false;
    let mut saw_or = false;
    let mut conditions = Vec::with_capacity(1 + rest.len());
    conditions.push(first);

    for (op, cond) in rest {
        match op {
            LogicalOp::And => saw_and = true,
            LogicalOp::Or => saw_or = true,
        }
        conditions.push(cond);
    }

    if saw_and && saw_or {
        return Err(nom::Err::Error(nom::error::Error::new(
            chain_start,
            nom::error::ErrorKind::Verify,
        )));
    }

    let logical_op = if saw_or {
        LogicalOp::Or
    } else {
        LogicalOp::And
    };

    Ok((
        input,
        vec![Cage {
            kind: CageKind::Filter,
            conditions,
            logical_op,
        }],
    ))
}

/// Parse: having condition and condition2
/// HAVING is for filtering on aggregates after GROUP BY
pub fn parse_having_clause(input: &str) -> IResult<&str, Vec<Condition>> {
    let (input, _) = tag_no_case("having").parse(input)?;
    let (input, _) = multispace1(input)?;

    let chain_start = input;
    let (input, (first, rest)) = parse_condition_chain(input)?;

    if rest.iter().any(|(op, _)| *op == LogicalOp::Or) {
        return Err(nom::Err::Error(nom::error::Error::new(
            chain_start,
            nom::error::ErrorKind::Verify,
        )));
    }

    let mut conditions = Vec::with_capacity(1 + rest.len());
    conditions.push(first);
    conditions.extend(rest.into_iter().map(|(_, cond)| cond));

    Ok((input, conditions))
