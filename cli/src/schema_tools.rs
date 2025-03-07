//! Modular schema tooling (`qail schema ...`).

use crate::colors::*;
use anyhow::{Context, Result, anyhow, bail};
use qail_core::migrate::{CommentTarget, Schema, parse_qail, parse_qail_file, to_qail_string};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const ORDER_FILE: &str = "_order.qail";
const STRICT_ENV_VAR: &str = "QAIL_SCHEMA_STRICT_MANIFEST";
const STRICT_DIRECTIVE: &str = "qail: strict-manifest";
const STRICT_SHORTHAND: &str = "!strict";
const QAIL_HEADER: &str = "# QAIL Schema\n\n";

#[derive(Debug, Default)]
struct OrderReport {
    strict_manifest: bool,
    duplicate_entries: Vec<String>,
    unresolved_entries: Vec<String>,
    unlisted_modules: Vec<String>,
}

/// Run schema diagnostics for modular schema sources.
pub fn doctor_schema(schema_source: &str, fail_on_warning: bool) -> Result<()> {
    let root = resolve_schema_root(Path::new(schema_source))?;
    let mut errors = Vec::<String>::new();
    let mut warnings = Vec::<String>::new();

    let module_files = if root.is_dir() {
        let mut files = Vec::new();
        collect_module_files(&root, &mut files)?;
        sort_paths_lexical(&root, &mut files);
        files
    } else {
        vec![root.clone()]
    };

    if root.is_dir() && module_files.is_empty() {
        errors.push(format!(
            "Schema directory '{}' has no .qail modules",
            root.display()
        ));
    }

    if root.is_dir() {
        let order_report = inspect_order_file(&root, &module_files)?;
        if order_report.strict_manifest {
            if order_report.unlisted_modules.is_empty() {
                println!("{} strict manifest: enabled", "✓".green());
            } else {
                errors.push(format!(
                    "Strict manifest enabled but {} unlisted module(s): {}",
                    order_report.unlisted_modules.len(),
                    order_report.unlisted_modules.join(", ")
                ));
            }
        } else if !order_report.unlisted_modules.is_empty() {
            warnings.push(format!(
                "{} module(s) are not listed in {}: {}",
                order_report.unlisted_modules.len(),
                ORDER_FILE,
                order_report.unlisted_modules.join(", ")
            ));
        }

        for d in order_report.duplicate_entries {
            warnings.push(format!("Duplicate {} entry: {}", ORDER_FILE, d));
        }
        for r in order_report.unresolved_entries {
            errors.push(format!("Unresolved {} entry: {}", ORDER_FILE, r));
        }
    }

    // Detect object collisions across modules.
    let mut table_defs: HashMap<String, Vec<String>> = HashMap::new();
    let mut index_defs: HashMap<String, Vec<String>> = HashMap::new();
    let mut function_defs: HashMap<String, Vec<String>> = HashMap::new();

    for module in &module_files {
        let content = fs::read_to_string(module)
            .with_context(|| format!("Failed to read module '{}'", module.display()))?;
        let parsed = parse_qail(&content)
            .map_err(|e| anyhow!("Failed to parse module '{}': {}", module.display(), e))?;
        let rel = rel_path(&root, module);

        for table in parsed.tables.keys() {
            table_defs
                .entry(table.clone())
                .or_default()
                .push(rel.clone());
        }
        for index in &parsed.indexes {
            index_defs
                .entry(index.name.clone())
                .or_default()
                .push(rel.clone());
        }
        for func in &parsed.functions {
            let sig = format!("{}({})", func.name, func.args.join(", "));
            function_defs.entry(sig).or_default().push(rel.clone());
        }
    }

    for (name, files) in table_defs.iter().filter(|(_, v)| v.len() > 1) {
        errors.push(format!(
            "Table '{}' is defined in multiple modules: {}",
            name,
            files.join(", ")
        ));
    }
