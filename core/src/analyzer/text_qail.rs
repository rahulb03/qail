//! Shared helpers for recognizing QAIL text queries in source files.

use super::rust_ast::sql_semantics::classify_sql_kind;

/// Action keywords that can begin a QAIL text query.
pub const QAIL_ACTION_PREFIXES: [&str; 26] = [
    "get", "set", "add", "del", "with", "make", "mod", "insert", "delete", "create", "count",
    "cnt", "export", "put", "merge", "truncate", "explain", "lock", "search", "upsert", "scroll",
    "begin", "commit", "rollback", "call", "session",
];

/// String literal extracted from a text source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextLiteral {
    pub text: String,
    /// 1-based source line where literal content starts (after opening quote).
    pub start_line: usize,
    /// 1-based source column where literal content starts (after opening quote).
    pub start_column: usize,
    /// 1-based source line where literal content ends (position before closing quote).
    pub end_line: usize,
    /// 1-based source column where literal content ends (position before closing quote).
    pub end_column: usize,
}

/// Best-effort classifier for whether text begins with a QAIL action keyword.
pub fn looks_like_qail_query(text: &str) -> bool {
    if classify_sql_kind(text).is_some() {
        return false;
    }

    let head = text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    QAIL_ACTION_PREFIXES.contains(&head.as_str())
}

/// Best-effort classifier for whether text begins like a SQL query.
pub fn looks_like_sql_query(text: &str) -> bool {
    let head = text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    matches!(
        head.as_str(),
        "select" | "insert" | "update" | "delete" | "merge" | "with"
    )
}

/// Trim a query payload and remove a trailing semicolon, returning byte bounds.
///
/// Returned bounds are `(start, end)` over the original input string.
pub fn trim_query_bounds(text: &str) -> Option<(usize, usize)> {
    let start = first_non_ws_idx(text)?;
    let mut end = trim_end_ws_idx(text, text.len());
    if end <= start {
        return None;
    }

    if text[..end].ends_with(';') {
        end = trim_end_ws_idx(text, end - 1);
    }

    if end <= start {
        None
    } else {
        Some((start, end))
    }
}

/// Convert an offset inside `literal.text` to absolute (line, column), both 1-based.
pub fn literal_offset_to_line_col(literal: &TextLiteral, offset: usize) -> (usize, usize) {
    let capped = offset.min(literal.text.len());
    let mut rel_line = 0usize;
    let mut rel_col = 0usize;

    for ch in literal.text[..capped].chars() {
        if ch == '\n' {
            rel_line += 1;
            rel_col = 0;
        } else {
            rel_col += 1;
        }
    }

    let line = literal.start_line + rel_line;
    let col = if rel_line == 0 {
        literal.start_column + rel_col
    } else {
        1 + rel_col
    };

    (line, col)
}

/// Extract quoted literals from a source file while ignoring line comments.
///
/// Supports:
