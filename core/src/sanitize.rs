//! AST structural sanitization for untrusted input.
//!
//! The text parser enforces identifier constraints (alphanumeric + `_` + `.`),
//! but externally provided ASTs (binary endpoints, APIs, generated payloads, etc.)
//! may bypass parser-level identifier checks and still reach execution.
//!
//! Call [`validate_ast`](crate::sanitize::validate_ast) on any `Qail` obtained from an untrusted source
//! (binary endpoint, external API, etc.) before execution.

use crate::ast::{
    Action, ConflictAction, Expr, MergeAction, MergeSource, Qail, TableConstraint, Value,
};
use std::fmt;

/// Error returned when AST structural validation fails.
#[derive(Debug, Clone)]
pub struct SanitizeError {
    pub field: String,
    pub value: String,
    pub reason: String,
}

impl fmt::Display for SanitizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "AST validation failed: {} '{}' — {}",
            self.field, self.value, self.reason
        )
    }
}

impl std::error::Error for SanitizeError {}

/// Maximum identifier length (PostgreSQL NAMEDATALEN - 1).
const MAX_IDENT_LEN: usize = 63;
const MAX_RAW_FUNCTION_LEN: usize = 1024;

/// Validate that an identifier matches the parser grammar: `[a-zA-Z0-9_.]`.
///
/// Also rejects empty identifiers and those exceeding PostgreSQL's 63-char limit.
fn is_safe_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= MAX_IDENT_LEN
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Validate an identifier, returning a `SanitizeError` if invalid.
fn check_ident(field: &str, value: &str) -> Result<(), SanitizeError> {
    if is_safe_identifier(value) {
        Ok(())
    } else {
        Err(SanitizeError {
            field: field.to_string(),
            value: value.chars().take(40).collect(),
            reason: "identifier parts must match [a-zA-Z0-9_] and be ≤63 chars".to_string(),
        })
    }
}

fn check_named_param(field: &str, value: &str) -> Result<(), SanitizeError> {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Err(SanitizeError {
            field: field.to_string(),
            value: String::new(),
            reason: "named parameter cannot be empty".to_string(),
        });
    };

    if (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        Ok(())
    } else {
        Err(SanitizeError {
            field: field.to_string(),
            value: value.chars().take(40).collect(),
            reason: "named parameters must match [a-zA-Z_][a-zA-Z0-9_]*".to_string(),
        })
    }
}

fn check_raw_function_value(field: &str, value: &str) -> Result<(), SanitizeError> {
    if value.len() <= MAX_RAW_FUNCTION_LEN
        && !value.contains('\0')
        && !value.contains(';')
        && !value.contains("--")
        && !value.contains("/*")
        && !value.contains("*/")
    {
        Ok(())
    } else {
        Err(SanitizeError {
            field: field.to_string(),
            value: value.chars().take(40).collect(),
            reason: "raw function values cannot contain NUL, statement separators, or comments"
                .to_string(),
        })
    }
}

fn contains_unquoted_statement_delimiter(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0 {
