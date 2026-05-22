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
        (multispace0, char(','), multispace0),
        map(super::base::parse_bare_identifier, str::to_string),
    )
    .parse(input)
}

/// `search depth|breadth first by a, b set ord`
fn parse_cte_search(input: &str) -> IResult<&str, CteSearch> {
    let (input, _) = tag_no_case("search").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, order) = nom::branch::alt((
        nom::combinator::value(CteSearchOrder::DepthFirst, tag_no_case("depth")),
        nom::combinator::value(CteSearchOrder::BreadthFirst, tag_no_case("breadth")),
    ))
    .parse(input)?;
    let (input, _) = (
        multispace1,
        tag_no_case("first"),
        multispace1,
        tag_no_case("by"),
        multispace1,
    )
        .parse(input)?;
    let (input, by) = parse_name_list(input)?;
    let (input, _) = (multispace1, tag_no_case("set"), multispace1).parse(input)?;
    let (input, set_column) = super::base::parse_bare_identifier(input)?;
    Ok((
        input,
        CteSearch {
            order,
            by,
            set_column: set_column.to_string(),
        },
    ))
}

/// `cycle a, b set is_cycle using path`
fn parse_cte_cycle(input: &str) -> IResult<&str, CteCycle> {
    let (input, _) = tag_no_case("cycle").parse(input)?;
    let (input, _) = multispace1(input)?;
    let (input, columns) = parse_name_list(input)?;
    let (input, _) = (multispace1, tag_no_case("set"), multispace1).parse(input)?;
    let (input, set_column) = super::base::parse_bare_identifier(input)?;
    let (input, _) = (multispace1, tag_no_case("using"), multispace1).parse(input)?;
    let (input, using_column) = super::base::parse_bare_identifier(input)?;
    Ok((
        input,
        CteCycle {
            columns,
            set_column: set_column.to_string(),
            using_column: using_column.to_string(),
        },
    ))
}

/// Strict recursive CTE parser pipeline (steps 2-6 from QA spec).
///
/// 1. Split body on top-level `UNION ALL`
/// 2. Parse both halves strictly (no raw-SQL fallback)
/// 3. Validate: base must NOT reference CTE name, recursive MUST reference it
/// 4. Build CTEDef structurally with both base_query and recursive_query
fn parse_recursive_cte_strict<'a>(
    remaining_input: &'a str,
    name: &str,
    columns: Vec<String>,
    body: &str,
) -> IResult<&'a str, CTEDef> {
    // Step 3: Split on top-level UNION ALL
    let (base_str, recursive_str) = split_top_level_union_all(body).map_err(|_| {
        nom::Err::Failure(nom::error::Error::new(
            remaining_input,
            nom::error::ErrorKind::Verify,
        ))
    })?;

    // Step 4: Parse both halves strictly
    let base_query = parse_qail_strict(base_str.trim()).map_err(|_| {
        nom::Err::Failure(nom::error::Error::new(
            remaining_input,
            nom::error::ErrorKind::Verify,
        ))
    })?;

    let recursive_query = parse_qail_strict(recursive_str.trim()).map_err(|_| {
        nom::Err::Failure(nom::error::Error::new(
            remaining_input,
            nom::error::ErrorKind::Verify,
        ))
    })?;

    // Step 5: Validate recursive invariants
    // Base must NOT reference CTE name
    if contains_ident_outside_quotes_comments(base_str, name) {
        return Err(nom::Err::Failure(nom::error::Error::new(
            remaining_input,
            nom::error::ErrorKind::Verify,
        )));
    }

    // Recursive part MUST reference CTE name
    if !contains_ident_outside_quotes_comments(recursive_str, name) {
        return Err(nom::Err::Failure(nom::error::Error::new(
            remaining_input,
            nom::error::ErrorKind::Verify,
        )));
    }

    // Step 6: Build CTEDef structurally
    Ok((
        remaining_input,
        CTEDef {
            name: name.to_string(),
            recursive: true,
            columns,
            base_query: Box::new(base_query),
            recursive_query: Some(Box::new(recursive_query)),
