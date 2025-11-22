use super::*;

const BATCH_SAVEPOINT: &str = "qail_batch";

async fn rollback_query_savepoint(conn: &mut qail_pg::PooledConnection, savepoint: &str) {
    if let Err(e) = conn.rollback_to(savepoint).await {
        tracing::warn!(
            savepoint = %savepoint,
            error = %e,
            "Batch query savepoint rollback failed"
        );
        return;
    }
    if let Err(e) = conn.release_savepoint(savepoint).await {
        tracing::warn!(
            savepoint = %savepoint,
            error = %e,
            "Batch query savepoint release after rollback failed"
        );
    }
}

fn mark_transaction_results_rolled_back(results: &mut [BatchQueryResult]) {
    for result in results.iter_mut().filter(|result| result.success) {
        result.success = false;
        result.rows = None;
        result.count = None;
        result.error = Some("Rolled back due to batch transaction error".to_string());
    }
}

fn record_write_cache_invalidations(
    cmd: &qail_core::ast::Qail,
    pending: &mut std::collections::BTreeSet<String>,
) {
    pending.extend(cache_tables_for_qail(cmd));
}

fn batch_should_invalidate_after_close(
    batch_has_write: bool,
    transaction: bool,
    had_error: bool,
) -> bool {
    batch_has_write && !(transaction && had_error)
}

/// Execute a batch of Qail queries (POST /qail/batch).
pub async fn execute_batch(
    State(state): State<Arc<GatewayState>>,
    extensions: axum::http::Extensions,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Result<Json<BatchResponse>, ApiError> {
    let auth = authenticate_request(state.as_ref(), &headers).await?;
    let body = axum::body::to_bytes(request.into_body(), state.config.max_request_body_bytes)
        .await
        .map_err(|e| ApiError::parse_error(e.to_string()))?;
    let request: BatchRequest =
        crate::json_input::decode_typed(&body, crate::json_input::JsonInputLimits::default())
            .map_err(|e| ApiError::parse_error(e.to_string()))?;

    if request.queries.is_empty() {
        return Err(ApiError::bad_request("EMPTY_BATCH", "Empty query batch"));
    }

    if request.queries.len() > state.config.max_batch_queries {
        return Err(ApiError::bad_request(
            "BATCH_TOO_LARGE",
            format!(
                "Batch size {} exceeds maximum of {}",
                request.queries.len(),
                state.config.max_batch_queries,
            ),
        ));
    }

    tracing::info!(
        "Executing batch of {} queries (txn={}, user: {})",
        request.queries.len(),
        request.transaction,
        auth.user_id
    );

    let mut results = Vec::with_capacity(request.queries.len());
    let mut success_count = 0;
    let mut conn: Option<qail_pg::PooledConnection> = None;
    let mut batch_has_write = false;
    let mut pending_cache_invalidations = std::collections::BTreeSet::new();

    let mut had_error = false;

    for (index, query_text) in request.queries.iter().enumerate() {
        let query_text = query_text.trim();

        let mut cmd = match qail_core::parser::parse(query_text) {
            Ok(cmd) => cmd,
            Err(e) => {
                results.push(BatchQueryResult {
                    index,
                    success: false,
                    rows: None,
                    count: None,
                    error: Some(format!("Parse error: {}", e)),
                });
                if request.transaction {
                    had_error = true;
                    break;
                }
                continue;
            }
        };

        if let Err(e) = reject_dangerous_action(&cmd) {
