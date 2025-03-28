//! Shared SQL statement kind classification for analyzer modules.
//!
//! This classifier is quote/parenthesis aware and checks top-level SQL tokens,
//! so it avoids the broad `contains(...)` heuristics used previously.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SqlStmtKind {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
    Truncate,
    Copy,
    Lock,
    Create,
    Alter,
    Comment,
    Grant,
    Revoke,
    Analyze,
    Vacuum,
    Reindex,
    Cluster,
    Refresh,
    Drop,
}

impl SqlStmtKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::Merge => "MERGE",
            Self::Truncate => "TRUNCATE",
            Self::Copy => "COPY",
            Self::Lock => "LOCK",
            Self::Create => "CREATE",
            Self::Alter => "ALTER",
            Self::Comment => "COMMENT",
            Self::Grant => "GRANT",
            Self::Revoke => "REVOKE",
            Self::Analyze => "ANALYZE",
            Self::Vacuum => "VACUUM",
            Self::Reindex => "REINDEX",
            Self::Cluster => "CLUSTER",
            Self::Refresh => "REFRESH",
            Self::Drop => "DROP",
        }
    }
}

/// Classify SQL statement kind from raw SQL text.
pub(crate) fn classify_sql_kind(sql: &str) -> Option<SqlStmtKind> {
    let normalized = normalize_whitespace(sql);
    if normalized.is_empty() {
        return None;
    }

    let starts_with_dml = statement_starts_with_keyword(&normalized, "SELECT")
        || statement_starts_with_keyword(&normalized, "INSERT")
        || statement_starts_with_keyword(&normalized, "UPDATE")
        || statement_starts_with_keyword(&normalized, "DELETE")
        || statement_starts_with_keyword(&normalized, "MERGE")
        || statement_starts_with_keyword(&normalized, "TRUNCATE")
        || statement_starts_with_keyword(&normalized, "COPY")
        || statement_starts_with_keyword(&normalized, "LOCK")
        || statement_starts_with_keyword(&normalized, "CREATE")
        || statement_starts_with_keyword(&normalized, "ALTER")
        || statement_starts_with_keyword(&normalized, "COMMENT")
        || statement_starts_with_keyword(&normalized, "GRANT")
        || statement_starts_with_keyword(&normalized, "REVOKE")
        || statement_starts_with_keyword(&normalized, "ANALYZE")
        || statement_starts_with_keyword(&normalized, "VACUUM")
        || statement_starts_with_keyword(&normalized, "REINDEX")
        || statement_starts_with_keyword(&normalized, "CLUSTER")
        || statement_starts_with_keyword(&normalized, "REFRESH")
        || statement_starts_with_keyword(&normalized, "DROP");
    let starts_with_wrapper = statement_starts_with_keyword(&normalized, "WITH")
        || statement_starts_with_keyword(&normalized, "EXPLAIN");
    if !starts_with_dml && !starts_with_wrapper {
        return None;
    }

    let mut candidates = Vec::new();
    if let Some(pos) = find_keyword_top_level_from(&normalized, "SELECT", 0) {
        candidates.push((pos, SqlStmtKind::Select));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "INSERT", 0) {
        candidates.push((pos, SqlStmtKind::Insert));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "UPDATE", 0) {
        candidates.push((pos, SqlStmtKind::Update));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "DELETE", 0) {
        candidates.push((pos, SqlStmtKind::Delete));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "MERGE", 0) {
        candidates.push((pos, SqlStmtKind::Merge));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "TRUNCATE", 0) {
        candidates.push((pos, SqlStmtKind::Truncate));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "COPY", 0) {
        candidates.push((pos, SqlStmtKind::Copy));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "LOCK", 0) {
        candidates.push((pos, SqlStmtKind::Lock));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "CREATE", 0) {
        candidates.push((pos, SqlStmtKind::Create));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "ALTER", 0) {
        candidates.push((pos, SqlStmtKind::Alter));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "COMMENT", 0) {
        candidates.push((pos, SqlStmtKind::Comment));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "GRANT", 0) {
        candidates.push((pos, SqlStmtKind::Grant));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "REVOKE", 0) {
        candidates.push((pos, SqlStmtKind::Revoke));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "ANALYZE", 0) {
        candidates.push((pos, SqlStmtKind::Analyze));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "VACUUM", 0) {
        candidates.push((pos, SqlStmtKind::Vacuum));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "REINDEX", 0) {
        candidates.push((pos, SqlStmtKind::Reindex));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "CLUSTER", 0) {
        candidates.push((pos, SqlStmtKind::Cluster));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "REFRESH", 0) {
        candidates.push((pos, SqlStmtKind::Refresh));
    }
    if let Some(pos) = find_keyword_top_level_from(&normalized, "DROP", 0) {
        candidates.push((pos, SqlStmtKind::Drop));
