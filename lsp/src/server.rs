//! QAIL Language Server Core

use qail_core::analyzer::{
    QueryCall, TextLiteral, detect_query_calls, extract_text_literals, looks_like_qail_query,
    looks_like_sql_query, trim_query_bounds,
};
use qail_core::ast::{Condition, Expr, MergeAction, MergeSource, Qail, Value};
use qail_core::build::{
    QailUsage, Schema as BuildSchema, ValidationDiagnosticKind, scan_source_text,
    source_uses_super_admin_without_allow, validate_against_schema_diagnostics,
};
use qail_core::parse;
use qail_core::schema::Schema;
use qail_core::schema_source::{ResolvedSchemaSource, resolve_schema_source};
use qail_core::validator::Validator;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer};

use crate::utf16::Utf16Index;

/// QAIL Language Server
#[derive(Debug)]
pub struct QailLanguageServer {
    pub client: Client,
    pub documents: RwLock<HashMap<String, OpenDocument>>,
    pub schemas: RwLock<HashMap<PathBuf, WorkspaceSchemaCache>>,
}

#[derive(Debug)]
pub struct OpenDocument {
    pub text: String,
    pub version: i32,
}

#[derive(Debug)]
pub struct WorkspaceSchemaCache {
    pub schema_path: PathBuf,
    pub schema_watch_mtimes: Vec<(PathBuf, Option<SystemTime>)>,
    pub validator: Option<Arc<Validator>>,
    pub build_schema: Option<BuildSchema>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmbeddedQueryKind {
    Qail,
    Sql,
}

#[derive(Debug, Clone)]
pub(crate) struct EmbeddedQuery {
    pub kind: EmbeddedQueryKind,
    pub text: String,
    pub start_line: usize,
    pub start_column: usize,
    pub end_line: usize,
    pub end_column: usize,
}

impl QailLanguageServer {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            documents: RwLock::new(HashMap::new()),
            schemas: RwLock::new(HashMap::new()),
        }
    }

    pub fn try_load_schema_from_uri(&self, uri: &str) -> Option<PathBuf> {
        let file_path = uri_to_file_path(uri)?;

        for candidate_dir in schema_probe_dirs(&file_path) {
            let Some(source) = resolve_schema_for_candidate_dir(&candidate_dir) else {
                continue;
            };
            let Ok(source) = source else {
                if let Ok(mut schemas) = self.schemas.write() {
                    schemas.remove(&candidate_dir);
                }
                return Some(candidate_dir);
            };
            let schema_watch_mtimes = schema_watch_signature(&source);
            let needs_reload = self
                .schemas
                .read()
                .ok()
                .and_then(|schemas| {
                    schemas.get(&candidate_dir).map(|cached| {
                        cached.schema_path != source.root
                            || cached.schema_watch_mtimes != schema_watch_mtimes
                    })
                })
                .unwrap_or(true);

            if needs_reload {
                self.load_schema_from_dir(&candidate_dir, source, schema_watch_mtimes);
            }

            return Some(candidate_dir);
        }

        None
    }

    fn load_schema_from_dir(
        &self,
        workspace_root: &Path,
        source: ResolvedSchemaSource,
        schema_watch_mtimes: Vec<(PathBuf, Option<SystemTime>)>,
    ) {
        let Ok(content) = source.read_merged() else {
