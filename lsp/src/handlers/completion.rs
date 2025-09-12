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
