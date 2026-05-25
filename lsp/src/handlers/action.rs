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
}

fn extract_first_single_quoted(input: &str) -> Option<String> {
    let start = input.find('\'')? + 1;
    let end = start + input.get(start..)?.find('\'')?;
    Some(input.get(start..end)?.to_string())
}

fn extract_single_quoted_after(input: &str, marker: &str) -> Option<String> {
    let start = input.find(marker)? + marker.len();
    let end = start + input.get(start..)?.find('\'')?;
    Some(input.get(start..end)?.to_string())
}

fn range_to_offsets(index: &Utf16Index<'_>, range: &Range) -> Option<(usize, usize)> {
    let start = index.position_to_offset(range.start)?;
    let end = index.position_to_offset(range.end)?;
    (start <= end).then_some((start, end))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_identifier_occurrence(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }

    let bytes = haystack.as_bytes();
    let mut cursor = 0usize;

    while let Some(found) = haystack.get(cursor..).and_then(|s| s.find(needle)) {
        let start = cursor + found;
        let end = start + needle.len();
        let prev_is_ident = start
            .checked_sub(1)
            .and_then(|idx| bytes.get(idx))
            .is_some_and(|b| is_ident_byte(*b));
        let next_is_ident = bytes.get(end).is_some_and(|b| is_ident_byte(*b));

        if !prev_is_ident && !next_is_ident {
            return Some((start, end));
        }

        cursor = end;
    }

    None
}

fn replacement_edit_for_diagnostic(
    content: &str,
    diagnostic: &Diagnostic,
    from: &str,
    to: &str,
) -> Option<TextEdit> {
    let index = Utf16Index::new(content);
    let (range_start, range_end) = range_to_offsets(&index, &diagnostic.range)?;
    let snippet = content.get(range_start..range_end)?;
    let (local_start, local_end) = find_identifier_occurrence(snippet, from)?;
    let abs_start = range_start + local_start;
    let abs_end = range_start + local_end;

    Some(TextEdit {
        range: Range {
            start: index.offset_to_position(abs_start),
            end: index.offset_to_position(abs_end),
        },
        new_text: to.to_string(),
    })
}

fn with_rls_insertion_rel(snippet: &str) -> Option<usize> {
    if let Some(build_idx) = find_method_call_outside_non_code(snippet, ".build") {
        return Some(build_idx);
    }

    let trimmed_len = snippet.trim_end_matches(char::is_whitespace).len();
    if trimmed_len == 0 {
        return None;
    }

    if snippet.as_bytes().get(trimmed_len.saturating_sub(1)) == Some(&b';') {
        return Some(trimmed_len.saturating_sub(1));
    }

    Some(trimmed_len)
}

fn with_rls_edit_for_diagnostic(content: &str, diagnostic: &Diagnostic) -> Option<TextEdit> {
    let index = Utf16Index::new(content);
    let (range_start, range_end) = range_to_offsets(&index, &diagnostic.range)?;
    let snippet = content.get(range_start..range_end)?;

    if !has_qail_constructor_outside_non_code(snippet)
        || has_method_call_outside_non_code(snippet, ".with_rls")
        || has_method_call_outside_non_code(snippet, ".rls")
    {
        return None;
    }

    let insertion_rel = with_rls_insertion_rel(snippet)?;
    let insertion_offset = range_start + insertion_rel;
    let pos = index.offset_to_position(insertion_offset);

    Some(TextEdit {
        range: Range {
            start: pos,
            end: pos,
        },
        new_text: ".with_rls(&ctx)?".to_string(),
    })
}

fn missing_tenant_scope_edit(
    content: &str,
    diagnostic: &Diagnostic,
    new_text: &str,
) -> Option<TextEdit> {
    let index = Utf16Index::new(content);
