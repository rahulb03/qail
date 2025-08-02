//! PostgreSQL MERGE parsing.

use super::base::{parse_bare_identifier, parse_identifier};
use super::clauses::parse_condition;
use super::expressions::parse_expression;
use crate::ast::*;
use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::tag_no_case,
    character::complete::{char, multispace0, multispace1},
    combinator::{map, opt, value},
    multi::{many0, many1, separated_list1},
    sequence::delimited,
};
use std::collections::HashSet;

/// Parse the body after `merge <target>`.
pub fn parse_merge_after_target<'a>(
    input: &'a str,
    table: &'a str,
    ctes: Vec<CTEDef>,
) -> IResult<&'a str, Qail> {
    let (input, target_alias) = parse_optional_alias(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = tag_no_case("using").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, source) = parse_merge_source(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = tag_no_case("on").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, on) = parse_and_conditions(input)?;
    let (input, _) = multispace0(input)?;
    let (input, clauses) = many1(parse_merge_clause).parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, returning) = opt(nom::sequence::preceded(
        (tag_no_case("returning"), multispace1),
        super::clauses::parse_column_list,
    ))
    .parse(input)?;
    let (input, _) = multispace0(input)?;

    Ok((
        input,
        Qail {
            action: Action::Merge,
            table: table.to_string(),
            columns: vec![],
            returning,
            ctes,
            merge: Some(Merge {
                target_alias,
                source,
                on,
                clauses,
            }),
            ..Default::default()
        },
    ))
}

fn parse_merge_source(input: &str) -> IResult<&str, MergeSource> {
    let (input, source) = alt((parse_query_source, parse_table_source)).parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, alias) = parse_optional_alias(input)?;

    Ok((
        input,
        match source {
            MergeSource::Table { name, only, .. } => MergeSource::Table { name, alias, only },
            MergeSource::Query { query, .. } => MergeSource::Query { query, alias },
        },
    ))
}

fn parse_table_source(input: &str) -> IResult<&str, MergeSource> {
    let (input, only) = parse_only_keyword(input)?;
    map(parse_identifier, |name: &str| MergeSource::Table {
        name: name.to_string(),
        alias: None,
        only,
    })
    .parse(input)
}

/// Optional `only` before a relation name. PostgreSQL reserves ONLY, so a
/// relation literally named `only` needs quoting there too.
pub(crate) fn parse_only_keyword(input: &str) -> IResult<&str, bool> {
    match (
        tag_no_case::<_, _, nom::error::Error<&str>>("only"),
        multispace1,
    )
        .parse(input)
    {
        Ok((remaining, _)) => Ok((remaining, true)),
        Err(_) => Ok((input, false)),
    }
}

fn parse_query_source(input: &str) -> IResult<&str, MergeSource> {
    let (input, query) = delimited(
        (char('('), multispace0),
        super::parse_root,
        (multispace0, char(')')),
    )
    .parse(input)?;
    if !matches!(query.action, Action::Get | Action::With) {
        return Err(merge_shape_error(input));
    }

    Ok((
        input,
        MergeSource::Query {
            query: Box::new(query),
            alias: None,
        },
    ))
}

fn parse_optional_alias(input: &str) -> IResult<&str, Option<String>> {
    let (input, _) = multispace0(input)?;
    if let Ok((remaining, _)) = tag_no_case::<_, _, nom::error::Error<&str>>("as").parse(input) {
        let (remaining, _) = multispace1(remaining)?;
        let (remaining, alias) = parse_bare_identifier(remaining)?;
        return Ok((remaining, Some(alias.to_string())));
    }
