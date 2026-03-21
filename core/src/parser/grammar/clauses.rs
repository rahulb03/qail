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
}

fn parse_condition_chain(input: &str) -> IResult<&str, ConditionChain> {
    let (input, first) = parse_condition(input)?;
    let (input, rest) = many0((
        multispace0,
        alt((
            value(LogicalOp::And, tag_no_case("and")),
            value(LogicalOp::Or, tag_no_case("or")),
        )),
        multispace1,
        parse_condition,
    ))
    .parse(input)?;

    let chain = rest
        .into_iter()
        .map(|(_, op, _, cond)| (op, cond))
        .collect();
    Ok((input, (first, chain)))
}

/// Parse conditions with and/or
pub fn parse_conditions(input: &str) -> IResult<&str, Vec<Condition>> {
    let (input, first) = parse_condition(input)?;
    // Use multispace0 before and/or to handle IS NULL case (trailing space already consumed)
    let (input, rest) = many0(preceded(
        (
            multispace0,
            alt((tag_no_case("and"), tag_no_case("or"))),
            multispace1,
        ),
        parse_condition,
    ))
    .parse(input)?;

    let mut conditions = vec![first];
    conditions.extend(rest);
    Ok((input, conditions))
}

/// Parse single condition: column op value OR exists (subquery) OR not exists (subquery)
pub fn parse_condition(input: &str) -> IResult<&str, Condition> {
    // Special case: EXISTS (subquery) and NOT EXISTS (subquery) - unary operators
    if let Ok((input, _)) = tag_no_case::<_, _, nom::error::Error<&str>>("not exists")(input) {
        let (input, _) = multispace0(input)?;
        let (input, _) = char('(').parse(input)?;
        let (input, _) = multispace0(input)?;
        let (input, subquery) = super::parse_root(input)?;
        let (input, _) = multispace0(input)?;
        let (input, _) = char(')').parse(input)?;
        return Ok((
            input,
            Condition {
                left: Expr::Named("".to_string()),
                op: Operator::NotExists,
                value: Value::Subquery(Box::new(subquery)),
                is_array_unnest: false,
            },
        ));
    }
    if let Ok((input, _)) = tag_no_case::<_, _, nom::error::Error<&str>>("exists")(input) {
        let (input, _) = multispace0(input)?;
        let (input, _) = char('(').parse(input)?;
        let (input, _) = multispace0(input)?;
        let (input, subquery) = super::parse_root(input)?;
        let (input, _) = multispace0(input)?;
        let (input, _) = char(')').parse(input)?;
        return Ok((
            input,
            Condition {
                left: Expr::Named("".to_string()),
                op: Operator::Exists,
                value: Value::Subquery(Box::new(subquery)),
                is_array_unnest: false,
            },
        ));
    }

    // Normal case: column op value
    let (input, left_expr) = parse_expression(input)?;
    let (input, _) = multispace0(input)?;

    let (input, op) = parse_operator(input)?;
    let (input, _) = multispace0(input)?;

    let (input, value) = if op.is_postfix() {
        (input, Value::Null)
    } else if op.is_range() {
        let (input, min_val) = parse_value(input)?;
        let (input, _) = multispace1(input)?;
        let (input, _) = tag_no_case("and").parse(input)?;
        let (input, _) = multispace1(input)?;
        let (input, max_val) = parse_value(input)?;
        // Store as array with 2 elements [min, max]
        (input, Value::Array(vec![min_val, max_val]))
    } else if matches!(op, Operator::In | Operator::NotIn) {
        let (input, _) = multispace0(input)?;
        if let Ok((input, _)) = char::<_, nom::error::Error<&str>>('(').parse(input) {
            let (input, _) = multispace0(input)?;
            let (input, values) =
                separated_list0((multispace0, char(','), multispace0), parse_value).parse(input)?;
            let (input, _) = multispace0(input)?;
            let (input, _) = char(')').parse(input)?;
            if values.is_empty() {
                return Err(nom::Err::Error(nom::error::Error::new(
                    input,
                    nom::error::ErrorKind::SeparatedList,
                )));
            }
            (input, Value::Array(values))
        } else {
            parse_value(input)?
        }
    } else if let Ok((i, val)) = parse_value(input) {
        (i, val)
    } else {
        let trimmed = input.trim_start();
        if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Err(nom::Err::Error(nom::error::Error::new(
                input,
                nom::error::ErrorKind::Digit,
            )));
        }
        let (i, col_name) = parse_identifier(input)?;
        (i, Value::Column(col_name.to_string()))
    };

    Ok((
        input,
        Condition {
            left: left_expr,
            op,
            value,
            is_array_unnest: false,
        },
    ))
}

/// Parse: order by col [asc|desc], col2 [asc|desc]
pub fn parse_order_by_clause(input: &str) -> IResult<&str, Vec<Cage>> {
    let (input, _) = tag_no_case("order").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, _) = tag_no_case("by").parse(input)?;
    let (input, _) = multispace1(input)?;

    let (input, sorts) =
        separated_list1((multispace0, char(','), multispace0), parse_sort_column).parse(input)?;

    Ok((input, sorts))
