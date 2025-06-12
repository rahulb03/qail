//! Semantic Rust analyzer using shared scanner/IR utilities.
//!
//! This module intentionally avoids `syn` so analyzer mode and build mode
//! use one semantic extraction path for QAIL usage and SQL-literal detection.

use std::fs;
use std::path::Path;

use crate::analyzer::{CodeReference, QueryType};

use super::sql_semantics::classify_sql_kind;

/// Rust source analyzer backed by QAIL semantic scanner.
pub struct RustAnalyzer;

impl RustAnalyzer {
    /// Scan a Rust file for QAIL patterns.
    pub fn scan_file(path: &Path) -> Vec<CodeReference> {
        let content = match fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };

        let mut usages = Vec::new();
        crate::build::scanner::scan_file_silent(&path.display().to_string(), &content, &mut usages);

        usages
            .into_iter()
            .map(|usage| CodeReference {
                file: path.to_path_buf(),
                line: usage.line,
                table: usage.table.clone(),
                columns: usage.columns,
                query_type: QueryType::Qail,
                snippet: usage_to_snippet(&usage.action, &usage.table),
            })
            .collect()
    }

    /// Check if this is a Rust project (has Cargo.toml)
    pub fn is_rust_project(path: &Path) -> bool {
        let cargo_toml = if path.is_file() {
            path.parent().map(|p| p.join("Cargo.toml"))
        } else {
            Some(path.join("Cargo.toml"))
        };

        cargo_toml.map(|p| p.exists()).unwrap_or(false)
    }

    /// Scan a directory for Rust files.
    pub fn scan_directory(dir: &Path) -> Vec<CodeReference> {
        let mut refs = Vec::new();
        Self::scan_dir_recursive(dir, &mut refs);
        refs
    }

    fn scan_dir_recursive(dir: &Path, refs: &mut Vec<CodeReference>) {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };

        for entry in entries.flatten() {
            let path = entry.path();

            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name == "target" || name == ".git" || name == "node_modules" {
                    continue;
                }
                Self::scan_dir_recursive(&path, refs);
            } else if path.extension().is_some_and(|e| e == "rs") {
                refs.extend(Self::scan_file(&path));
            }
        }
    }
}

fn usage_to_snippet(action: &str, table: &str) -> String {
    match action {
        "GET" => format!("Qail::get(\"{}\")", table),
        "ADD" => format!("Qail::add(\"{}\")", table),
        "SET" => format!("Qail::set(\"{}\")", table),
        "DEL" => format!("Qail::del(\"{}\")", table),
        "PUT" => format!("Qail::put(\"{}\")", table),
        "TYPED" => format!("Qail::typed(/* {} */)", table),
        _ => format!("Qail::get(\"{}\")", table),
    }
}

// =============================================================================
// Raw SQL Detection (for VS Code extension)
// =============================================================================

/// A raw SQL statement detected in Rust source code.
#[derive(Debug, Clone)]
pub struct RawSqlMatch {
