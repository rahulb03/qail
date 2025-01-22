use std::collections::HashSet;

use super::super::rust_ast::sql_semantics::{SqlStmtKind, classify_sql_kind};

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

pub(super) fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn sanitize_sql_for_reference_scan(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if starts_with_bytes(bytes, i, b"--") {
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'\n' {
                    out.push('\n');
                    i += 1;
                    break;
                }
                out.push(' ');
                i += 1;
            }
            continue;
        }

        if starts_with_bytes(bytes, i, b"/*") {
            out.push(' ');
            out.push(' ');
            i += 2;
            while i < bytes.len() {
                if starts_with_bytes(bytes, i, b"*/") {
                    out.push(' ');
                    out.push(' ');
                    i += 2;
                    break;
                }
                push_sql_sanitized_byte(bytes[i], &mut out);
                i += 1;
            }
            continue;
        }

        if bytes[i] == b'\'' {
            out.push(' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    out.push(' ');
                    i += 1;
                    if bytes.get(i).copied() == Some(b'\'') {
                        out.push(' ');
                        i += 1;
                        continue;
                    }
                    break;
                }
                push_sql_sanitized_byte(bytes[i], &mut out);
                i += 1;
            }
            continue;
        }

        if let Some((tag, end)) = sql_dollar_quote_tag(input, i) {
            for b in &bytes[i..end] {
                push_sql_sanitized_byte(*b, &mut out);
            }
            i = end;
            while i < bytes.len() {
                if input
                    .get(i..)
                    .is_some_and(|tail| tail.starts_with(tag.as_str()))
                {
                    for b in &bytes[i..i + tag.len()] {
                        push_sql_sanitized_byte(*b, &mut out);
                    }
                    i += tag.len();
                    break;
                }
                push_sql_sanitized_byte(bytes[i], &mut out);
                i += 1;
            }
            continue;
        }

        out.push(bytes[i] as char);
        i += 1;
    }

    out
}

fn push_sql_sanitized_byte(byte: u8, out: &mut String) {
    if byte == b'\n' {
        out.push('\n');
    } else {
        out.push(' ');
    }
}

fn sql_dollar_quote_tag(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(start).copied() != Some(b'$') {
        return None;
    }
    if bytes.get(start + 1).copied() == Some(b'$') {
        return Some(("$$".to_string(), start + 2));
    }

    let mut cursor = start + 1;
    let first = bytes.get(cursor).copied()?;
    if first.is_ascii_digit() || !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    cursor += 1;

    while cursor < bytes.len() && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_') {
        cursor += 1;
    }
    if bytes.get(cursor).copied() != Some(b'$') {
        return None;
    }

    Some((input.get(start..=cursor)?.to_string(), cursor + 1))
}

fn starts_with_bytes(haystack: &[u8], idx: usize, needle: &[u8]) -> bool {
    haystack
        .get(idx..idx.saturating_add(needle.len()))
        .is_some_and(|slice| slice == needle)
}

fn advance_sql_quoted_index(bytes: &[u8], idx: usize, quote: u8) -> Option<usize> {
    let b = *bytes.get(idx)?;
    if b == quote {
        if bytes.get(idx + 1).copied() == Some(quote) {
            return Some(idx + 2);
        }
        return None;
    }
    if b == b'\\' && idx + 1 < bytes.len() {
        return Some(idx + 2);
    }
    Some(idx + 1)
}

fn push_column_ref(name: &str, cols: &mut Vec<String>, seen: &mut HashSet<String>) {
    let name = name.trim();
    if !name.is_empty() && seen.insert(name.to_string()) {
        cols.push(name.to_string());
    }
}

pub(super) fn parse_sql_references(sql: &str) -> Vec<(SqlStmtKind, String, Vec<String>)> {
    parse_sql_references_with_cte_aliases(sql, &[])
}

fn parse_sql_references_with_cte_aliases(
    sql: &str,
    inherited_cte_aliases: &[String],
) -> Vec<(SqlStmtKind, String, Vec<String>)> {
    let sanitized = sanitize_sql_for_reference_scan(sql);
    let normalized = normalize_whitespace(&sanitized);
    let cte_parts = parse_sql_cte_parts(&normalized, inherited_cte_aliases);
    let mut refs = cte_parts
        .as_ref()
        .map(|parts| parts.references.clone())
        .unwrap_or_default();
    let local_cte_aliases = cte_parts
        .as_ref()
        .map(|parts| parts.aliases.as_slice())
        .unwrap_or(&[]);

    let classified_kind = classify_sql_kind(&normalized);

    if classified_kind == Some(SqlStmtKind::Select) {
        refs.extend(parse_sql_select_references(
            &normalized,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
        refs.extend(parse_sql_nested_query_references(
            &normalized,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
        refs.extend(parse_sql_set_operation_references(
            &normalized,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
        dedupe_sql_references(&mut refs);
        return refs;
    }

    if let Some(kind) = classified_kind
        && is_sql_utility_reference_kind(kind)
    {
        refs.extend(parse_sql_utility_references(
            &normalized,
            kind,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
        refs.extend(parse_sql_nested_query_references(
            &normalized,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
        dedupe_sql_references(&mut refs);
        return refs;
    }

    if let Some((kind, table, columns)) = parse_sql_reference(&normalized) {
        let is_cte_alias = cte_parts.as_ref().is_some_and(|parts| {
            parts
                .aliases
                .iter()
                .any(|alias| sql_ident_eq(alias, &table))
        });
        let is_inherited_cte_alias = inherited_cte_aliases
            .iter()
            .any(|alias| sql_ident_eq(alias, &table));
        if !is_cte_alias && !is_inherited_cte_alias {
            refs.push((kind, table, columns));
        }
        refs.extend(parse_sql_auxiliary_write_references(
            &normalized,
            kind,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
        refs.extend(parse_sql_insert_select_references(
            &normalized,
            kind,
            inherited_cte_aliases,
            local_cte_aliases,
        ));
    }
    refs.extend(parse_sql_nested_query_references(
        &normalized,
        inherited_cte_aliases,
        local_cte_aliases,
    ));
    dedupe_sql_references(&mut refs);

    refs
}

fn is_sql_utility_reference_kind(kind: SqlStmtKind) -> bool {
    matches!(
        kind,
        SqlStmtKind::Create
            | SqlStmtKind::Alter
            | SqlStmtKind::Comment
            | SqlStmtKind::Grant
            | SqlStmtKind::Revoke
            | SqlStmtKind::Analyze
            | SqlStmtKind::Vacuum
            | SqlStmtKind::Reindex
            | SqlStmtKind::Cluster
            | SqlStmtKind::Refresh
            | SqlStmtKind::Drop
    )
}

fn parse_sql_nested_query_references(
    sql: &str,
    inherited_cte_aliases: &[String],
    local_cte_aliases: &[String],
) -> Vec<(SqlStmtKind, String, Vec<String>)> {
    let bytes = sql.as_bytes();
    let mut refs = Vec::new();
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;
    let mut aliases = inherited_cte_aliases.to_vec();
    aliases.extend(local_cte_aliases.iter().cloned());

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if let Some(next) = advance_sql_quoted_index(bytes, i, q) {
                i = next;
                continue;
            }
            in_quote = None;
            i += 1;
            continue;
        }

        match b {
            b'\'' | b'"' | b'`' => in_quote = Some(b),
            b'(' => {
                if let Some((segment, end)) = balanced_paren_segment(sql, i) {
                    let nested = normalize_whitespace(segment.trim());
                    if classify_sql_kind(&nested).is_some() {
                        refs.extend(parse_sql_references_with_cte_aliases(&nested, &aliases));
                        i = end;
                        continue;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    refs
}

fn dedupe_sql_references(refs: &mut Vec<(SqlStmtKind, String, Vec<String>)>) {
    let mut seen = HashSet::new();
    refs.retain(|(kind, table, columns)| {
        seen.insert(format!(
            "{}\x1e{}\x1e{}",
            kind.as_str(),
            table,
            columns.join("\x1f")
        ))
    });
}

#[derive(Debug, Clone)]
struct SqlTableSource {
    table: String,
    alias: String,
}

fn parse_sql_select_references(
    sql: &str,
    inherited_cte_aliases: &[String],
    local_cte_aliases: &[String],
) -> Vec<(SqlStmtKind, String, Vec<String>)> {
    let Some(select_idx) = find_keyword_top_level_from(sql, "SELECT", 0) else {
        return Vec::new();
    };
    let Some(from_idx) = find_keyword_top_level_from(sql, "FROM", select_idx + "SELECT".len())
    else {
        return Vec::new();
    };
    let Some(columns_raw) = sql
        .get(select_idx + "SELECT".len()..from_idx)
        .map(str::trim)
    else {
        return Vec::new();
    };

    let sources = parse_sql_select_table_sources(
        sql,
        from_idx + "FROM".len(),
        inherited_cte_aliases,
        local_cte_aliases,
    );
    if sources.is_empty() {
        return Vec::new();
    }

    let columns_by_source =
        collect_sql_select_columns_by_source(sql, columns_raw, from_idx, &sources);

    sources
        .into_iter()
        .zip(columns_by_source)
        .map(|(source, columns)| (SqlStmtKind::Select, source.table, columns))
        .collect()
}

fn parse_sql_select_table_sources(
    sql: &str,
    start: usize,
    inherited_cte_aliases: &[String],
    local_cte_aliases: &[String],
) -> Vec<SqlTableSource> {
    let mut sources = Vec::new();
    let mut cursor = start;
    let from_end = top_level_sql_clause_start(
        sql,
        start,
        &[
            "WHERE",
            "GROUP BY",
            "HAVING",
            "ORDER BY",
            "LIMIT",
            "OFFSET",
            "FETCH",
            "FOR",
            "UNION",
            "INTERSECT",
            "EXCEPT",
            "WINDOW",
            "RETURNING",
        ],
    )
    .unwrap_or(sql.len());

    loop {
        cursor = skip_sql_ws(sql.as_bytes(), cursor);
        if cursor >= from_end {
            break;
        }

        if starts_with_keyword_at(sql, cursor, "LATERAL") {
            cursor = skip_sql_ws(sql.as_bytes(), cursor + "LATERAL".len());
        }
        if starts_with_keyword_at(sql, cursor, "ONLY") {
