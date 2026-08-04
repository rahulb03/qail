//! Completion Handler - QAIL syntax suggestions

use std::collections::HashSet;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;

use crate::server::{EmbeddedQueryKind, QailLanguageServer};
use crate::utf16::Utf16Index;

/// QAIL keyword completions
const QAIL_KEYWORDS: &[(&str, &str)] = &[
    (
        "get",
        "SELECT query - get users fields id, email where id = :id",
    ),
    (
        "set",
        "UPDATE query - set users values name = :name where id = :id",
    ),
    (
        "add",
        "INSERT query - add users fields name, email values :name, :email",
    ),
    (
        "insert",
        "INSERT query - insert users fields name, email values :name, :email",
    ),
    ("count", "COUNT query - count users fields id"),
    ("cnt", "COUNT query - cnt users fields id"),
    ("export", "COPY TO query - export users fields id"),
    ("make", "DDL query - make users fields id:int"),
    ("create", "DDL query - create users fields id:int"),
    ("del", "DELETE query - del users where id = :id"),
    ("delete", "DELETE query - delete users where id = :id"),
    (
        "with",
        "CTE query - with recent as (get users fields id) get recent fields id",
    ),
    ("call", "CALL command - call refresh_materialized_views()"),
    (
        "do",
        "DO block - do $$ BEGIN RAISE NOTICE 'ok'; END; $$ language plpgsql",
    ),
    (
        "session set",
        "Session command - session set statement_timeout = '5000'",
    ),
    (
        "session show",
        "Session command - session show statement_timeout",
    ),
    (
        "session reset",
        "Session command - session reset statement_timeout",
    ),
    ("begin", "Transaction command - begin"),
    ("commit", "Transaction command - commit"),
    ("rollback", "Transaction command - rollback"),
];

/// QAIL operator completions
const QAIL_OPERATORS: &[(&str, &str)] = &[
    ("fields", "Select output columns"),
    ("where", "Filter rows"),
    ("order by", "Sort rows"),
    ("limit", "Limit row count"),
    ("offset", "Skip row count"),
    ("group by", "Group rows"),
    ("having", "Filter grouped rows"),
    ("on conflict", "UPSERT conflict handling"),
    ("join", "Join another table"),
    ("left join", "LEFT JOIN another table"),
    ("inner join", "INNER JOIN another table"),
];

impl QailLanguageServer {
    /// Handle completion request
    pub async fn handle_completion(
        &self,
        params: CompletionParams,
    ) -> Result<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri.to_string();
        let position = params.text_document_position.position;
        let query = self.extract_query_at_position(&uri, position);
        let mut items = Vec::new();

        if uri.ends_with(".rs") {
            let in_builder_context = self
                .with_document(&uri, |text| rust_builder_context(text, position))
                .unwrap_or(false);

            if !in_builder_context && query.is_none() {
                return Ok(None);
            }

            if in_builder_context {
                push_builder_method_items(&mut items);
            }

            if let Some(embedded) = query
                && embedded.kind == EmbeddedQueryKind::Qail
            {
                push_qail_keyword_items(&mut items);
                push_qail_operator_items(&mut items);
                if let Some(validator) = self.schema_validator_for_uri(&uri) {
                    push_schema_items(&mut items, validator.as_ref());
                }
            }
        } else {
            push_qail_keyword_items(&mut items);
            push_qail_operator_items(&mut items);

            if let Some(validator) = self.schema_validator_for_uri(&uri) {
                push_schema_items(&mut items, validator.as_ref());
            }
        }

        if items.is_empty() {
            return Ok(None);
        }

        let mut seen = HashSet::new();
        items.retain(|item| seen.insert(item.label.clone()));

        Ok(Some(CompletionResponse::Array(items)))
    }
}

fn rust_builder_context(content: &str, position: Position) -> bool {
    let index = Utf16Index::new(content);
    let Some(offset) = index.position_to_offset(position) else {
        return false;
    };

    let stmt_start = rust_statement_start_before(content, offset);

    content
        .get(stmt_start..offset)
        .is_some_and(rust_context_contains_qail_constructor)
}

fn rust_context_contains_qail_constructor(context: &str) -> bool {
    #[derive(Clone, Copy)]
    enum LexState {
        Code,
        LineComment,
        BlockComment { depth: usize },
        String { escaped: bool },
        Char { escaped: bool },
        RawString { hashes: usize },
    }

    let bytes = context.as_bytes();
    let limit = bytes.len();
    let mut i = 0usize;
    let mut state = LexState::Code;

    while i < limit {
        match state {
            LexState::Code => {
                if bytes[i] == b'/' && i + 1 < limit && bytes[i + 1] == b'/' {
                    state = LexState::LineComment;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'/' && i + 1 < limit && bytes[i + 1] == b'*' {
                    state = LexState::BlockComment { depth: 1 };
                    i += 2;
                    continue;
                }
                if let Some((raw_start, hashes)) = rust_raw_string_start(bytes, i, limit) {
                    state = LexState::RawString { hashes };
                    i = raw_start;
                    continue;
                }
                if bytes[i] == b'"' {
                    state = LexState::String { escaped: false };
                    i += 1;
                    continue;
                }
                if bytes[i] == b'\'' && rust_char_literal_end(bytes, i, limit).is_some() {
                    state = LexState::Char { escaped: false };
                    i += 1;
                    continue;
                }
                if starts_with_bytes(bytes, i, b"Qail::")
                    && (i == 0 || !is_ident_byte(bytes[i - 1]))
                {
                    return true;
                }
                i += 1;
            }
            LexState::LineComment => {
                if bytes[i] == b'\n' {
                    state = LexState::Code;
                }
                i += 1;
            }
            LexState::BlockComment { depth } => {
                if bytes[i] == b'/' && i + 1 < limit && bytes[i + 1] == b'*' {
                    state = LexState::BlockComment { depth: depth + 1 };
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < limit && bytes[i + 1] == b'/' {
                    if depth == 1 {
                        state = LexState::Code;
                    } else {
                        state = LexState::BlockComment { depth: depth - 1 };
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            LexState::String { escaped } => {
                if escaped {
                    state = LexState::String { escaped: false };
                } else if bytes[i] == b'\\' {
                    state = LexState::String { escaped: true };
                } else if bytes[i] == b'"' {
                    state = LexState::Code;
                }
                i += 1;
            }
            LexState::Char { escaped } => {
                if escaped {
                    state = LexState::Char { escaped: false };
                } else if bytes[i] == b'\\' {
                    state = LexState::Char { escaped: true };
                } else if bytes[i] == b'\'' {
                    state = LexState::Code;
                }
                i += 1;
            }
            LexState::RawString { hashes } => {
                if bytes[i] == b'"' && rust_raw_string_closes(bytes, i, hashes, limit) {
                    state = LexState::Code;
                    i += 1 + hashes;
                } else {
                    i += 1;
                }
            }
        }
    }

    false
}

fn rust_statement_start_before(content: &str, offset: usize) -> usize {
    #[derive(Clone, Copy)]
    enum LexState {
        Code,
        LineComment,
        BlockComment { depth: usize },
        String { escaped: bool },
        Char { escaped: bool },
        RawString { hashes: usize },
    }

    let bytes = content.as_bytes();
    let limit = offset.min(bytes.len());
    let mut stmt_start = 0;
    let mut i = 0;
    let mut state = LexState::Code;

    while i < limit {
        match state {
            LexState::Code => {
                if bytes[i] == b'/' && i + 1 < limit && bytes[i + 1] == b'/' {
                    state = LexState::LineComment;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'/' && i + 1 < limit && bytes[i + 1] == b'*' {
                    state = LexState::BlockComment { depth: 1 };
                    i += 2;
                    continue;
                }
                if let Some((raw_start, hashes)) = rust_raw_string_start(bytes, i, limit) {
                    state = LexState::RawString { hashes };
                    i = raw_start;
                    continue;
                }
                if bytes[i] == b'"' {
                    state = LexState::String { escaped: false };
                    i += 1;
                    continue;
                }
                if bytes[i] == b'\'' && rust_char_literal_end(bytes, i, limit).is_some() {
                    state = LexState::Char { escaped: false };
                    i += 1;
                    continue;
                }
                if matches!(bytes[i], b';' | b'{' | b'}') {
                    stmt_start = i + 1;
                }
                i += 1;
            }
            LexState::LineComment => {
                if bytes[i] == b'\n' {
                    state = LexState::Code;
                }
                i += 1;
            }
            LexState::BlockComment { depth } => {
                if bytes[i] == b'/' && i + 1 < limit && bytes[i + 1] == b'*' {
                    state = LexState::BlockComment { depth: depth + 1 };
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < limit && bytes[i + 1] == b'/' {
                    if depth == 1 {
                        state = LexState::Code;
                    } else {
                        state = LexState::BlockComment { depth: depth - 1 };
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            LexState::String { escaped } => {
                if escaped {
                    state = LexState::String { escaped: false };
                } else if bytes[i] == b'\\' {
                    state = LexState::String { escaped: true };
                } else if bytes[i] == b'"' {
                    state = LexState::Code;
                }
                i += 1;
            }
            LexState::Char { escaped } => {
                if escaped {
                    state = LexState::Char { escaped: false };
                } else if bytes[i] == b'\\' {
                    state = LexState::Char { escaped: true };
                } else if bytes[i] == b'\'' {
                    state = LexState::Code;
                }
                i += 1;
            }
            LexState::RawString { hashes } => {
                if bytes[i] == b'"' && rust_raw_string_closes(bytes, i, hashes, limit) {
                    state = LexState::Code;
                    i += 1 + hashes;
                } else {
                    i += 1;
                }
            }
        }
    }

    stmt_start
}

fn starts_with_bytes(haystack: &[u8], idx: usize, needle: &[u8]) -> bool {
    haystack
        .get(idx..idx.saturating_add(needle.len()))
        .is_some_and(|s| s == needle)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn rust_raw_string_start(bytes: &[u8], i: usize, limit: usize) -> Option<(usize, usize)> {
    let raw_idx = if bytes.get(i) == Some(&b'r') {
        i
    } else if matches!(bytes.get(i), Some(b'b' | b'c')) && bytes.get(i + 1) == Some(&b'r') {
        i + 1
    } else {
        return None;
    };

    let mut j = raw_idx + 1;
    let mut hashes = 0;
    while j < limit && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }

    (j < limit && bytes[j] == b'"').then_some((j + 1, hashes))
}

fn rust_raw_string_closes(bytes: &[u8], quote_idx: usize, hashes: usize, limit: usize) -> bool {
    quote_idx + 1 + hashes <= limit
        && bytes[quote_idx + 1..quote_idx + 1 + hashes]
            .iter()
            .all(|b| *b == b'#')
}

fn rust_char_literal_end(bytes: &[u8], start: usize, limit: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }

    let mut i = start + 1;
    let mut escaped = false;
    while i < limit {
        match bytes[i] {
            b'\n' | b'\r' if !escaped => return None,
            b'\\' if !escaped => escaped = true,
            b'\'' if !escaped => return (i > start + 1).then_some(i + 1),
            _ => escaped = false,
        }
        i += 1;
    }

    None
}

fn push_qail_keyword_items(items: &mut Vec<CompletionItem>) {
    for (keyword, doc) in QAIL_KEYWORDS {
        items.push(CompletionItem {
            label: keyword.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            detail: Some(doc.to_string()),
            insert_text: Some(format!("{} ", keyword)),
            ..Default::default()
        });
    }
}

fn push_qail_operator_items(items: &mut Vec<CompletionItem>) {
    for (op, doc) in QAIL_OPERATORS {
        items.push(CompletionItem {
            label: op.to_string(),
            kind: Some(CompletionItemKind::OPERATOR),
            detail: Some(doc.to_string()),
