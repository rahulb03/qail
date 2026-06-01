use qail_core::ast::{Operator, Value as QailValue};
use uuid::Uuid;

const MAX_FILTER_LIST_VALUES: usize = 256;
const MAX_FILTER_CLAUSES: usize = 128;
const MAX_IDENTIFIER_CSV_ITEMS: usize = 128;

/// SECURITY: Validate that a user-provided identifier (column name, sort key, select field)
/// contains only safe characters. Identifiers are written into SQL in non-parameterized
/// positions (SELECT list, WHERE left-side, ORDER BY), so they MUST NOT contain SQL syntax.
///
/// Allowed: dotted identifiers where each segment matches
/// `[A-Za-z_][A-Za-z0-9_]*` (e.g. `users`, `public.users`).
/// Rejected: quotes, semicolons, comments, parens, spaces, operators, etc.
pub(crate) fn is_safe_identifier(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 || s.contains("--") {
        return false;
    }
    s.split('.').all(|segment| {
        if segment.is_empty() || segment.len() > 63 {
            return false;
        }
        let mut bytes = segment.bytes();
        match bytes.next() {
            Some(b) if b.is_ascii_alphabetic() || b == b'_' => {}
            _ => return false,
        }
        bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// Parse a comma-separated identifier list.
///
/// Returns an error when any entry is empty or unsafe.
pub(crate) fn parse_identifier_csv(input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for raw in input.split(',') {
        let ident = raw.trim();
        if ident.is_empty() {
            return Err("Identifier list contains an empty entry".to_string());
        }
        if !is_safe_identifier(ident) {
            return Err(format!("Invalid identifier '{}'", ident));
        }
        if seen.insert(ident.to_string()) {
            if out.len() >= MAX_IDENTIFIER_CSV_ITEMS {
                return Err(format!(
                    "Identifier list contains more than {} entries",
                    MAX_IDENTIFIER_CSV_ITEMS
                ));
            }
            out.push(ident.to_string());
        }
    }

    if out.is_empty() {
        return Err("Identifier list cannot be empty".to_string());
    }

    Ok(out)
}

/// Parse the REST `select` parameter.
///
/// `*` is allowed only as the whole projection. Mixed projections such as
/// `*,id` are rejected because they make projection and tenant-guard behavior
/// ambiguous.
pub(crate) fn parse_select_columns(input: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for raw in input.split(',') {
        let ident = raw.trim();
        if ident.is_empty() {
            return Err("Select list contains an empty entry".to_string());
        }
        if ident == "*" {
            if input.split(',').count() != 1 {
                return Err("Wildcard select cannot be mixed with named columns".to_string());
            }
            return Ok(vec!["*".to_string()]);
        }
        if !is_safe_identifier(ident) {
            return Err(format!("Invalid select column '{}'", ident));
        }
        if seen.insert(ident.to_string()) {
            if out.len() >= MAX_IDENTIFIER_CSV_ITEMS {
                return Err(format!(
                    "Select list contains more than {} columns",
                    MAX_IDENTIFIER_CSV_ITEMS
                ));
            }
            out.push(ident.to_string());
        }
    }

    if out.is_empty() {
        return Err("Select list cannot be empty".to_string());
    }

    Ok(out)
}

/// Parse the REST `expand` parameter into flat and nested relation lists.
///
/// `nested:relation` is returned separately so callers that cannot represent
/// nested expansion can reject it explicitly instead of silently dropping it.
pub(crate) fn parse_expand_relations(
    expand: &str,
    max_expand_depth: usize,
) -> Result<(Vec<&str>, Vec<&str>), String> {
    let mut seen_flat = std::collections::HashSet::new();
    let mut seen_nested = std::collections::HashSet::new();
    let mut flat = Vec::new();
    let mut nested = Vec::new();

    for raw_relation in expand.split(',') {
        let relation = raw_relation.trim();
        if relation.is_empty() {
            return Err("Expand contains an empty relation".to_string());
        }

        if let Some(nested_relation) = relation.strip_prefix("nested:") {
            let nested_relation = nested_relation.trim();
            if nested_relation.is_empty() {
                return Err("Nested expand relation cannot be empty".to_string());
            }
            if !is_safe_identifier(nested_relation) {
                return Err(format!(
                    "Invalid nested expand relation '{}'",
                    nested_relation
                ));
            }
            if seen_nested.insert(nested_relation) {
                nested.push(nested_relation);
            }
        } else {
            if !is_safe_identifier(relation) {
                return Err(format!("Invalid expand relation '{}'", relation));
            }
            if seen_flat.insert(relation) {
                flat.push(relation);
            }
