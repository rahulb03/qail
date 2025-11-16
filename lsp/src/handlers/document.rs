//! Document lifecycle handlers

use crate::server::{OpenDocument, QailLanguageServer};
use tower_lsp::lsp_types::*;

impl QailLanguageServer {
    pub async fn handle_did_open(&self, params: DidOpenTextDocumentParams) {
        let TextDocumentItem {
            uri: document_uri,
            text,
            version,
            ..
        } = params.text_document;
        let uri = document_uri.to_string();

        self.try_load_schema_from_uri(&uri);
        let diagnostics = self.get_diagnostics(&text, &uri);

        if let Ok(mut docs) = self.documents.write() {
            docs.insert(uri, OpenDocument { text, version });
        }

        self.client
            .publish_diagnostics(document_uri, diagnostics, Some(version))
            .await;
    }

    pub async fn handle_did_change(&self, params: DidChangeTextDocumentParams) {
        let VersionedTextDocumentIdentifier {
            uri: document_uri,
            version,
        } = params.text_document;
        let uri = document_uri.to_string();

        if let Some(change) = params.content_changes.into_iter().last() {
            let text = change.text;

            self.try_load_schema_from_uri(&uri);
            let diagnostics = self.get_diagnostics(&text, &uri);

            let should_apply_change = if let Ok(mut docs) = self.documents.write() {
                let current_version = docs.get(&uri).map(|doc| doc.version);
                if !should_apply_version(current_version, version) {
                    false
                } else {
                    docs.insert(uri.clone(), OpenDocument { text, version });
                    true
                }
            } else {
                false
            };

            if !should_apply_change {
                return;
            }

            self.client
                .publish_diagnostics(document_uri, diagnostics, Some(version))
                .await;

            if is_schema_uri(&uri) {
                let docs_snapshot = self
                    .documents
                    .read()
                    .map(|docs| {
                        docs.iter()
                            .filter(|(doc_uri, _)| *doc_uri != &uri)
                            .map(|(doc_uri, doc)| (doc_uri.clone(), doc.text.clone(), doc.version))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

                for (doc_uri, doc_text, doc_version) in docs_snapshot {
                    let diagnostics = self.get_diagnostics(&doc_text, &doc_uri);
                    if let Ok(parsed_uri) = Url::parse(&doc_uri) {
                        self.client
                            .publish_diagnostics(parsed_uri, diagnostics, Some(doc_version))
                            .await;
                    }
                }
            }
        }
    }

    pub async fn handle_did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri.to_string();
        if let Ok(mut docs) = self.documents.write() {
            docs.remove(&uri);
        }

        self.client
            .publish_diagnostics(params.text_document.uri, Vec::new(), None)
            .await;
    }

    pub async fn handle_did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        let mut schema_touched = false;
        for change in &params.changes {
            if is_schema_uri(change.uri.as_str()) {
                schema_touched = true;
                self.try_load_schema_from_uri(change.uri.as_str());
            }
        }

        if !schema_touched {
            return;
        }

        let docs_snapshot = self
            .documents
            .read()
            .map(|docs| {
                docs.iter()
                    .map(|(uri, doc)| (uri.clone(), doc.text.clone(), doc.version))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        for (doc_uri, doc_text, doc_version) in docs_snapshot {
