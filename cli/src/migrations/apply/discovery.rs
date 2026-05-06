//! Migration file discovery and helper functions.

use super::types::{MigrateDirection, MigrationFile, MigrationPhase};
use anyhow::{Result, anyhow};
use std::fs;
use std::path::Path;

pub(super) fn phase_rank(phase: MigrationPhase) -> u8 {
    match phase {
        MigrationPhase::Expand => 0,
        MigrationPhase::Backfill => 1,
        MigrationPhase::Contract => 2,
    }
}

pub(super) fn detect_phase(name: &str) -> MigrationPhase {
    let lower = name.to_ascii_lowercase();
    if lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|part| part == "contract")
    {
        MigrationPhase::Contract
    } else if lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|part| part == "backfill")
    {
        MigrationPhase::Backfill
    } else {
        MigrationPhase::Expand
    }
}

pub(super) fn normalize_group_key(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let mut base = lower
        .trim_end_matches(".qail")
        .trim_end_matches(".up")
        .trim_end_matches(".down")
        .to_string();
    for token in [
        ".expand",
        ".backfill",
        ".contract",
        "_expand",
        "_backfill",
        "_contract",
        "-expand",
        "-backfill",
        "-contract",
    ] {
        if let Some(stripped) = base.strip_suffix(token) {
            base = stripped.to_string();
        }
    }
    base
}

pub(super) fn is_valid_ident(ident: &str) -> bool {
    let mut parts = ident.split('.');
    let mut seen = false;
    for part in &mut parts {
        seen = true;
        if part.is_empty()
            || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || !part
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            return false;
        }
    }
    seen
}

pub(super) fn unquote_sql_ident(token: &str) -> String {
    let cleaned = token
        .trim()
        .trim_end_matches(',')
        .trim_end_matches(';')
        .trim_matches('"')
        .trim_matches('`')
        .to_string();
    cleaned
        .split('.')
        .next_back()
        .unwrap_or(cleaned.as_str())
        .trim_matches('"')
        .trim_matches('`')
        .to_ascii_lowercase()
}

pub(super) fn parse_drop_targets(sql: &str) -> (Vec<String>, Vec<(String, String)>) {
    let mut tables = Vec::new();
    let mut columns = Vec::new();

    for stmt in split_sql_statements(sql) {
        let normalized = stmt.replace(['\n', '\t'], " ");
        let tokens: Vec<String> = normalized
            .split_whitespace()
            .map(|t| t.trim().to_string())
            .collect();
        if tokens.is_empty() {
            continue;
        }
        let upper: Vec<String> = tokens.iter().map(|t| t.to_ascii_uppercase()).collect();

        if upper.len() >= 3 && upper[0] == "DROP" && upper[1] == "TABLE" {
            let mut idx = 2usize;
            if upper.get(idx).is_some_and(|t| t == "IF")
                && upper.get(idx + 1).is_some_and(|t| t == "EXISTS")
            {
                idx += 2;
            }
            if upper.get(idx).is_some_and(|t| t == "ONLY") {
                idx += 1;
            }
            while let Some(name) = tokens.get(idx) {
                if upper
                    .get(idx)
                    .is_some_and(|t| matches!(t.as_str(), "CASCADE" | "RESTRICT"))
                {
                    break;
                }
                for part in name.split(',') {
                    let target = unquote_sql_ident(part);
                    if !target.is_empty() {
                        tables.push(target);
                    }
                }
                idx += 1;
            }
            continue;
        }

        if upper.len() >= 6 && upper[0] == "ALTER" && upper[1] == "TABLE" {
            let mut table_idx = 2usize;
            if upper.get(table_idx).is_some_and(|t| t == "IF")
                && upper.get(table_idx + 1).is_some_and(|t| t == "EXISTS")
            {
                table_idx += 2;
            }
            if upper.get(table_idx).is_some_and(|t| t == "ONLY") {
                table_idx += 1;
            }
            let Some(table_token) = tokens.get(table_idx) else {
                continue;
            };
            let table = unquote_sql_ident(table_token);

            let mut idx = table_idx + 1;
            while idx < upper.len() {
                let Some(relative_drop_idx) = upper[idx..].iter().position(|t| t == "DROP") else {
                    break;
                };
                idx += relative_drop_idx + 1;
                if upper.get(idx).is_some_and(|t| t == "COLUMN") {
                    idx += 1;
                }
                if upper.get(idx).is_some_and(|t| t == "IF")
                    && upper.get(idx + 1).is_some_and(|t| t == "EXISTS")
                {
                    idx += 2;
                }
                if upper
                    .get(idx)
                    .is_some_and(|t| matches!(t.as_str(), "CONSTRAINT" | "INDEX"))
                {
                    idx += 1;
                    continue;
                }
                if let Some(col_token) = tokens.get(idx) {
                    columns.push((table.clone(), unquote_sql_ident(col_token)));
                }
                idx += 1;
            }
        }
    }

    (tables, columns)
}

fn split_sql_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut dollar_quote: Option<String> = None;
    let mut i = 0usize;

    while i < sql.len() {
        if in_line_comment {
            let Some(ch) = sql[i..].chars().next() else {
                break;
            };
            if ch == '\n' {
                in_line_comment = false;
                current.push(' ');
            }
            i += ch.len_utf8();
            continue;
        }

        if in_block_comment {
            if sql[i..].starts_with("*/") {
                in_block_comment = false;
                i += 2;
            } else {
                i += sql[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
            continue;
        }

        if let Some(delim) = dollar_quote.as_deref() {
            if sql[i..].starts_with(delim) {
                current.push_str(delim);
                i += delim.len();
                dollar_quote = None;
            } else if let Some(ch) = sql[i..].chars().next() {
                current.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }

        let Some(ch) = sql[i..].chars().next() else {
            break;
        };

        if in_single {
            current.push(ch);
            if ch == '\'' {
                if sql[i + ch.len_utf8()..].starts_with('\'') {
                    current.push('\'');
                    i += ch.len_utf8() + 1;
                } else {
                    i += ch.len_utf8();
                    in_single = false;
                }
            } else {
                i += ch.len_utf8();
            }
            continue;
        }

        if in_double {
            current.push(ch);
            if ch == '"' {
                if sql[i + ch.len_utf8()..].starts_with('"') {
                    current.push('"');
                    i += ch.len_utf8() + 1;
                } else {
                    i += ch.len_utf8();
                    in_double = false;
                }
            } else {
                i += ch.len_utf8();
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                current.push(ch);
                i += ch.len_utf8();
            }
            '"' => {
                in_double = true;
                current.push(ch);
                i += ch.len_utf8();
            }
            '$' => {
                let Some(delim) = sql_dollar_quote_delimiter_at(sql, i) else {
                    current.push(ch);
                    i += ch.len_utf8();
                    continue;
                };
                current.push_str(delim);
                i += delim.len();
