//! Code Action Handler - SQL to QAIL Migration

use qail_core::analyzer::rust_ast::transformer::sql_to_qail;
use qail_core::analyzer::{FetchMethod, QueryCall, SqlType, detect_query_calls};
use std::collections::HashMap;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use crate::server::QailLanguageServer;
use crate::utf16::Utf16Index;

/// Map fetch method + SQL type to driver method
fn get_driver_method(fetch_method: FetchMethod, sql_type: SqlType) -> &'static str {
    match (fetch_method, sql_type) {
        (FetchMethod::FetchOptional, _) => "query_optional",
        (FetchMethod::FetchOne, _) => "query_one",
        (FetchMethod::Execute, _) => "execute",
        (_, SqlType::Select) => "query_as",
        (_, SqlType::Insert) => "query_one",
        (_, SqlType::Update) => "execute",
        (_, SqlType::Delete) => "execute",
        _ => "query_as",
    }
}

fn selection_overlaps_query(selection: &Range, query: &QueryCall) -> bool {
    let start = query.start_line.saturating_sub(1) as u32;
    let end = query.end_line.saturating_sub(1) as u32;
    selection.start.line <= end && selection.end.line >= start
}

fn query_block_start(lines: &[&str], query: &QueryCall) -> usize {
    let mut start = query.start_line.saturating_sub(1);
    if lines.is_empty() {
        return 0;
    }
    start = start.min(lines.len().saturating_sub(1));

    while start > 0 {
        let prev = lines[start - 1].trim_end();
        if prev.ends_with('=') {
            start -= 1;
            continue;
        }
        break;
    }

    start
}

fn expand_end_column(line: &str, end_column: usize) -> usize {
    let bytes = line.as_bytes();
    let mut col = end_column.min(bytes.len());

    while col < bytes.len() && bytes[col].is_ascii_whitespace() {
        col += 1;
    }

    if col < bytes.len() && bytes[col] == b'?' {
        col += 1;
    }

    while col < bytes.len() && bytes[col].is_ascii_whitespace() {
        col += 1;
    }

    if col < bytes.len() && bytes[col] == b';' {
        col += 1;
    }

    col
}

fn query_edit_range(content: &str, lines: &[&str], query: &QueryCall) -> Range {
    let start_line = query_block_start(lines, query);
    let end_line = query
        .end_line
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));
    let index = Utf16Index::new(content);

    let end_col_bytes = lines
        .get(end_line)
        .map(|line| expand_end_column(line, query.end_column))
        .unwrap_or(query.end_column);
    let end_col_utf16 = index
        .byte_col_to_utf16(end_line, end_col_bytes)
        .unwrap_or(end_col_bytes);

    Range {
        start: Position {
            line: start_line as u32,
            character: 0,
        },
        end: Position {
            line: end_line as u32,
            character: end_col_utf16 as u32,
        },
    }
}

fn diagnostic_code(diag: &Diagnostic) -> Option<&str> {
    match diag.code.as_ref()? {
        NumberOrString::String(code) => Some(code.as_str()),
        NumberOrString::Number(_) => None,
    }
}

fn parse_did_you_mean_replacement(message: &str) -> Option<(String, String)> {
    let marker = "Did you mean '";
    let marker_idx = message.find(marker)?;

    let missing = extract_first_single_quoted(message.get(..marker_idx)?)?;
    let suggestion = extract_single_quoted_after(message, marker)?;

    if missing.is_empty() || suggestion.is_empty() || missing == suggestion {
        return None;
    }

    Some((missing, suggestion))
