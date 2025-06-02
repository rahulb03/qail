//! Query pattern extractor using semantic text scanning.
//!
//! Detects database query calls and extracts:
//! - Full span of the entire call chain (for replacement)
//! - SQL string content
//! - SQL statement type (SELECT/INSERT/UPDATE/DELETE/UNKNOWN)
//! - Bind parameters with their expressions
//! - Fetch method (fetch_all/fetch_one/fetch_optional/execute/unknown)
//! - Return type (from turbofish)

use super::sql_semantics::{SqlStmtKind, classify_sql_kind};

/// SQL statement category for a detected query call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlType {
    Select,
    Insert,
    Update,
    Delete,
    Unknown,
}

impl SqlType {
    pub fn as_str(self) -> &'static str {
        match self {
            SqlType::Select => "SELECT",
            SqlType::Insert => "INSERT",
            SqlType::Update => "UPDATE",
            SqlType::Delete => "DELETE",
            SqlType::Unknown => "UNKNOWN",
        }
    }
}

/// Terminal fetch/execute method used by a detected query chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchMethod {
    FetchAll,
    FetchOne,
    FetchOptional,
    Execute,
    Unknown,
}

impl FetchMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            FetchMethod::FetchAll => "fetch_all",
            FetchMethod::FetchOne => "fetch_one",
            FetchMethod::FetchOptional => "fetch_optional",
            FetchMethod::Execute => "execute",
            FetchMethod::Unknown => "unknown",
        }
    }
}

/// A detected database query call.
#[derive(Debug, Clone)]
pub struct QueryCall {
    /// Start line (1-indexed)
    pub start_line: usize,
    /// Start column (0-indexed)
    pub start_column: usize,
    /// End line (1-indexed)
    pub end_line: usize,
    /// End column (0-indexed)
    pub end_column: usize,
    /// The raw SQL string
    pub sql: String,
    /// SQL statement category for migration tooling.
    pub sql_type: SqlType,
    /// Bind parameters in order (the expression source code)
    pub binds: Vec<String>,
    /// Terminal execution method in the chain.
    pub fetch_method: FetchMethod,
    pub return_type: Option<String>,
    /// The query function name (query, query_as, query_scalar)
    pub query_fn: String,
}

struct QueryFnPattern {
    full: &'static str,
    query_fn: &'static str,
    requires_colon_guard: bool,
}

const QUERY_PATTERNS: &[QueryFnPattern] = &[
    QueryFnPattern {
        full: "query_scalar",
        query_fn: "query_scalar",
        requires_colon_guard: true,
    },
    QueryFnPattern {
        full: "query_as",
        query_fn: "query_as",
        requires_colon_guard: true,
    },
    QueryFnPattern {
        full: "query",
        query_fn: "query",
        requires_colon_guard: true,
    },
];

/// Detect database query calls in Rust source code.
pub fn detect_query_calls(source: &str) -> Vec<QueryCall> {
    let bytes = source.as_bytes();
    let line_starts = compute_line_starts(source);
    let mut out = Vec::new();

    let mut i = 0usize;
    while i < bytes.len() {
        if starts_with(bytes, i, b"//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
