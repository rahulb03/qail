use crate::ast::values::IntervalUnit;
use crate::ast::*;
use nom::{
    IResult, Parser,
    branch::alt,
    bytes::complete::{tag, tag_no_case, take_while1},
    character::complete::{char, digit1, multispace0, multispace1},
    combinator::{map, map_res, opt, recognize, value},
    sequence::{delimited, preceded},
};

/// Parse a bare identifier (column, alias, or parameter name).
pub fn parse_bare_identifier(input: &str) -> IResult<&str, &str> {
    let (remaining, ident) =
        take_while1(|c: char| c.is_ascii_alphanumeric() || c == '_').parse(input)?;
    if is_valid_ident_part(ident) {
        Ok((remaining, ident))
    } else {
        Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::TakeWhile1,
        )))
    }
}

/// Parse checking identifier (table name, column name, or qualified name like table.column)
pub fn parse_identifier(input: &str) -> IResult<&str, &str> {
    let (remaining, ident) =
        take_while1(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.').parse(input)?;
    if ident.split('.').all(is_valid_ident_part) {
        Ok((remaining, ident))
    } else {
        Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::TakeWhile1,
        )))
    }
}

fn is_valid_ident_part(part: &str) -> bool {
    let mut chars = part.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Parse interval shorthand: 24h, 7d, 1w, 30m, 6mo, 1y
pub fn parse_interval(input: &str) -> IResult<&str, Value> {
    let (input, amount) = map_res(digit1, str::parse::<i64>).parse(input)?;

    let (input, unit) = alt((
        value(IntervalUnit::Month, tag_no_case("mo")),
        value(IntervalUnit::Second, tag_no_case("s")),
        value(IntervalUnit::Minute, tag_no_case("m")),
        value(IntervalUnit::Hour, tag_no_case("h")),
        value(IntervalUnit::Day, tag_no_case("d")),
        value(IntervalUnit::Week, tag_no_case("w")),
        value(IntervalUnit::Year, tag_no_case("y")),
    ))
    .parse(input)?;

    Ok((input, Value::Interval { amount, unit }))
}

/// Parse value: string, number, bool, null, $param, :named_param, interval, JSON
pub fn parse_value(input: &str) -> IResult<&str, Value> {
    alt((
        // Parameter: $1, $2
        map_res(preceded(char('$'), digit1), |d: &str| {
            d.parse::<usize>().map(Value::Param)
        }),
        // Named parameter: :name, :id, :user_id
        map(preceded(char(':'), parse_bare_identifier), |name: &str| {
            Value::NamedParam(name.to_string())
        }),
        // Boolean
        value(Value::Bool(true), tag_no_case("true")),
        value(Value::Bool(false), tag_no_case("false")),
        // Null
        value(Value::Null, tag_no_case("null")),
        // Triple-quoted multi-line string (must come before single/double quotes)
        parse_triple_quoted_string,
        // JSON object literal: { ... } or array: [ ... ]
        parse_json_literal,
        // String (double quoted) - allow empty strings
        parse_double_quoted_string,
        // String (single quoted) - allow empty strings
        parse_single_quoted_string,
        // Float (must check before int)
        map_res(
            recognize((opt(char('-')), digit1, char('.'), digit1)),
            |s: &str| {
                let value = s.parse::<f64>().map_err(|err| err.to_string())?;
                value
                    .is_finite()
                    .then_some(Value::Float(value))
                    .ok_or_else(|| "float literal must be finite".to_string())
            },
        ),
        // Interval shorthand before plain integers: 24h, 7d, 1w
        parse_interval,
        // Integer (last, after interval)
        map_res(recognize((opt(char('-')), digit1)), |s: &str| {
            s.parse::<i64>().map(Value::Int)
        }),
    ))
    .parse(input)
}

fn parse_single_quoted_string(input: &str) -> IResult<&str, Value> {
    parse_quoted_string(input, '\'')
}

fn parse_double_quoted_string(input: &str) -> IResult<&str, Value> {
    parse_quoted_string(input, '"')
}

fn parse_quoted_string(input: &str, quote: char) -> IResult<&str, Value> {
    if !input.starts_with(quote) {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Char,
        )));
    }

    let mut value = String::new();
    let mut index = quote.len_utf8();

    while index < input.len() {
        let Some(ch) = input.get(index..).and_then(|s| s.chars().next()) else {
            return Err(nom::Err::Error(nom::error::Error::new(
                input,
                nom::error::ErrorKind::Char,
            )));
        };
        index += ch.len_utf8();

        if ch == quote {
            if input[index..].starts_with(quote) {
                value.push(quote);
                index += quote.len_utf8();
            } else {
                return Ok((&input[index..], Value::String(value)));
            }
        } else {
            value.push(ch);
        }
    }

    Err(nom::Err::Error(nom::error::Error::new(
        input,
        nom::error::ErrorKind::Eof,
    )))
}

/// Parse triple-quoted multi-line string: '''content''' or """content"""
fn parse_triple_quoted_string(input: &str) -> IResult<&str, Value> {
    alt((
        // Triple single quotes
        map(
            delimited(
                tag("'''"),
                nom::bytes::complete::take_until("'''"),
                tag("'''"),
            ),
            |s: &str| Value::String(s.to_string()),
        ),
        // Triple double quotes
        map(
            delimited(
                tag("\"\"\""),
                nom::bytes::complete::take_until("\"\"\""),
                tag("\"\"\""),
            ),
            |s: &str| Value::String(s.to_string()),
        ),
    ))
    .parse(input)
}

/// Parse JSON object literal: { key: value, ... } or array: [...]
/// This captures the entire JSON structure as a string for Value::Json
fn parse_json_literal(input: &str) -> IResult<&str, Value> {
    // Determine if it's an object or array
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Tag,
        )));
    }

    let (open_char, close_char) = match trimmed.chars().next() {
        Some('{') => ('{', '}'),
        Some('[') => ('[', ']'),
        _ => {
            return Err(nom::Err::Error(nom::error::Error::new(
                input,
                nom::error::ErrorKind::Tag,
            )));
        }
    };

    // Count brackets to find matching close
    let mut depth = 0;
    let mut in_string = false;
    let mut escape_next = false;
    let mut end_pos = 0;

    for (i, c) in trimmed.char_indices() {
        if escape_next {
            escape_next = false;
            continue;
        }

        if c == '\\' && in_string {
            escape_next = true;
            continue;
        }

        if c == '"' {
            in_string = !in_string;
            continue;
        }

        if !in_string {
            if c == open_char {
                depth += 1;
            } else if c == close_char {
                depth -= 1;
                if depth == 0 {
                    end_pos = i + 1;
                    break;
                }
            }
        }
    }

    if depth != 0 || end_pos == 0 {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Eof,
        )));
    }

    let json_str = &trimmed[..end_pos];
    let _remaining = &trimmed[end_pos..];

    if serde_json::from_str::<serde_json::Value>(json_str).is_err() {
        return Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Verify,
        )));
    }

    // Calculate how much of original input we consumed (account for leading whitespace)
    let consumed = input.len() - trimmed.len() + end_pos;
    let remaining_original = &input[consumed..];

    Ok((remaining_original, Value::Json(json_str.to_string())))
}

/// Parse comparison operator
pub fn parse_operator(input: &str) -> IResult<&str, Operator> {
    alt((
        // Null-safe / boolean tests and SYMMETRIC before their prefixes.
        alt((
            value(
                Operator::IsNotDistinctFrom,
                tag_no_case("is not distinct from"),
            ),
            value(Operator::IsDistinctFrom, tag_no_case("is distinct from")),
            value(Operator::IsNotTrue, tag_no_case("is not true")),
            value(Operator::IsTrue, tag_no_case("is true")),
            value(Operator::IsNotFalse, tag_no_case("is not false")),
            value(Operator::IsFalse, tag_no_case("is false")),
            value(Operator::IsNotUnknown, tag_no_case("is not unknown")),
            value(Operator::IsUnknown, tag_no_case("is unknown")),
            value(
                Operator::NotBetweenSymmetric,
                tag_no_case("not between symmetric"),
            ),
            value(Operator::BetweenSymmetric, tag_no_case("between symmetric")),
        )),
        // Multi-char keyword operators first
        alt((
            value(Operator::NotBetween, tag_no_case("not between")),
            value(Operator::Between, tag_no_case("between")),
            value(Operator::IsNotNull, tag_no_case("is not null")),
            value(Operator::IsNull, tag_no_case("is null")),
            value(Operator::NotIn, tag_no_case("not in")),
            value(Operator::NotILike, tag_no_case("not ilike")),
            value(Operator::NotLike, tag_no_case("not like")),
            value(Operator::SimilarTo, tag_no_case("similar to")),
            value(Operator::JsonExists, tag_no_case("json_exists")),
            value(Operator::JsonQuery, tag_no_case("json_query")),
            value(Operator::JsonValue, tag_no_case("json_value")),
            value(Operator::Regex, tag_no_case("regex")),
            value(Operator::ILike, tag_no_case("ilike")),
            value(Operator::Like, tag_no_case("like")),
            value(Operator::In, tag_no_case("in")),
        )),
        // JSONPath and range/network operators, before their `<`, `>`, `@` prefixes.
        // Bare `@@` stays full-text search; JSONPath `@@` is `jsonpath_match`.
        alt((
            value(Operator::JsonPathExists, tag_no_case("jsonpath_exists")),
            value(Operator::JsonPathMatch, tag_no_case("jsonpath_match")),
            value(Operator::JsonPathExists, tag("@?")),
            value(Operator::SubnetOrEqual, tag("<<=")),
            value(Operator::SupernetOrEqual, tag(">>=")),
            value(Operator::StrictlyLeft, tag("<<")),
            value(Operator::StrictlyRight, tag(">>")),
            value(Operator::Adjacent, tag("-|-")),
            value(Operator::NotExtendsRight, tag("&<")),
            value(Operator::NotExtendsLeft, tag("&>")),
        )),
        // Multi-char symbol operators (before shorter prefixes)
        alt((
            value(Operator::RegexI, tag("~*")),
            value(Operator::JsonPathText, tag("#>>")),
            value(Operator::JsonPath, tag("#>")),
            value(Operator::TextSearch, tag("@@")),
            value(Operator::KeyExistsAny, tag("?|")),
            value(Operator::KeyExistsAll, tag("?&")),
            value(Operator::Contains, tag("@>")),
            value(Operator::ContainedBy, tag("<@")),
            value(Operator::Overlaps, tag("&&")),
            value(Operator::Gte, tag(">=")),
            value(Operator::Lte, tag("<=")),
            value(Operator::Ne, tag("!=")),
            value(Operator::Ne, tag("<>")),
        )),
        // Single char operators
