use super::base::parse_identifier;
use crate::ast::*;
use nom::{
    IResult, Parser,
    bytes::complete::tag_no_case,
    character::complete::{char, multispace0, multispace1},
    combinator::{map, opt},
    multi::separated_list1,
    sequence::{delimited, preceded},
};

/// Parse WITH clause including optional RECURSIVE keyword.
///
/// Grammar contract:
/// ```text
/// WITH [RECURSIVE] name[(cols)] AS ( <body> ) [, ...] <main-query>
/// ```
///
/// All CTE bodies are parsed strictly as QAIL DSL (no raw-SQL fallback).
///
/// When RECURSIVE is present, each CTE body must additionally:
/// - Must contain exactly one top-level `UNION ALL`
/// - Both halves must parse as valid QAIL (no raw-SQL fallback)
/// - Base must NOT reference the CTE name, recursive part MUST reference it
pub fn parse_with_clause(input: &str) -> IResult<&str, (Vec<CTEDef>, bool)> {
    let (input, _) = tag_no_case("with").parse(input)?;
    let (input, _) = multispace1(input)?;

    let (input, recursive) = opt(preceded(tag_no_case("recursive"), multispace1)).parse(input)?;
    let is_recursive = recursive.is_some();

    let (input, ctes) = separated_list1((multispace0, char(','), multispace0), |i| {
        parse_cte_definition(i, is_recursive)
    })
    .parse(input)?;

    Ok((input, (ctes, is_recursive)))
}

/// Parse a single CTE definition: name [(columns)] AS (subquery)
fn parse_cte_definition(input: &str, is_recursive: bool) -> IResult<&str, CTEDef> {
    // CTE name
    let (input, name) = parse_identifier(input)?;
    let (input, _) = multispace0(input)?;

    // Optional column list: (col1, col2, ...)
    let (input, columns) = opt(delimited(
        char('('),
        separated_list1(
            (multispace0, char(','), multispace0),
            map(parse_identifier, |s| s.to_string()),
        ),
        char(')'),
    ))
    .parse(input)?;
    let (input, _) = multispace0(input)?;

    // AS keyword
    let (input, _) = tag_no_case("as").parse(input)?;
    let (input, _) = multispace0(input)?;

    // AS [NOT] MATERIALIZED
    let (input, materialization) = opt(nom::sequence::terminated(
        nom::branch::alt((
            nom::combinator::value(
                CteMaterialization::NotMaterialized,
                (tag_no_case("not"), multispace1, tag_no_case("materialized")),
            ),
            nom::combinator::value(
                CteMaterialization::Materialized,
                tag_no_case("materialized"),
            ),
        )),
        multispace0,
    ))
    .parse(input)?;

    // Subquery in parentheses - extract content
    let (input, cte_body) =
        delimited(char('('), take_until_matching_paren, char(')')).parse(input)?;

    let cte_body = cte_body.trim();

    // SEARCH / CYCLE follow the body; encoders reject them on non-recursive CTEs.
    let (input, search) = opt(preceded(multispace1, parse_cte_search)).parse(input)?;
    let (input, cycle) = opt(preceded(multispace1, parse_cte_cycle)).parse(input)?;

    let mut cte = if is_recursive {
        // Strict recursive path: split on UNION ALL, parse both halves, validate invariants
        parse_recursive_cte_strict(input, name, columns.unwrap_or_default(), cte_body)?.1
    } else {
        // Non-recursive strict path: must be valid QAIL with full consumption.
        let base_query = parse_qail_strict(cte_body).map_err(|_| {
            nom::Err::Failure(nom::error::Error::new(input, nom::error::ErrorKind::Verify))
        })?;

        CTEDef {
            name: name.to_string(),
            recursive: false,
            columns: columns.unwrap_or_default(),
            base_query: Box::new(base_query),
            recursive_query: None,
            source_table: None,
            materialization: None,
            search: None,
            cycle: None,
        }
    };
    cte.materialization = materialization;
    cte.search = search;
    cte.cycle = cycle;
    Ok((input, cte))
}

fn parse_name_list(input: &str) -> IResult<&str, Vec<String>> {
    separated_list1(
