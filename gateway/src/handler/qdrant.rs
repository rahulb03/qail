//! Qdrant vector operation handlers.
//!
//! Routes QAIL vector actions (Search, Upsert, Scroll, CreateCollection,
//! DeleteCollection) to the Qdrant connection pool.

use axum::response::Json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{QueryResponse, ResponseMetadata};
use crate::GatewayState;
use crate::middleware::ApiError;

const ORIGINAL_POINT_ID_PAYLOAD_KEY: &str = "_qail_original_point_id";

/// Execute a Qdrant vector command.
///
/// Routes QAIL vector actions (Search, Upsert, Scroll, etc.) to the
/// Qdrant connection pool. Returns JSON-formatted scored points or
/// operation results.
pub(super) async fn execute_qdrant_cmd(
    state: &Arc<GatewayState>,
    auth: &crate::auth::AuthContext,
    mut cmd: qail_core::ast::Qail,
) -> Result<Json<QueryResponse>, ApiError> {
    use qail_core::ast::{Action, Distance as CoreDistance};

    ensure_qdrant_collection_management_allowed(auth, &cmd.action)?;
    ensure_qdrant_collection_name(&cmd.table)?;
    if matches!(cmd.action, Action::Search) {
        ensure_qdrant_vector_name(cmd.vector_name.as_deref())?;
    }

    let pool = state.qdrant_pool.as_ref().ok_or_else(|| {
        tracing::error!("Qdrant operation requested but no [qdrant] config");
        ApiError::with_code("QDRANT_NOT_CONFIGURED", "Qdrant not configured")
    })?;

    let mut conn = pool.get().await.map_err(|e| {
        tracing::error!("Qdrant pool error: {}", e);
        ApiError::with_code("QDRANT_CONNECTION_ERROR", "Qdrant connection failed")
    })?;

    let tenant_col = state.config.tenant_column.clone();
    if let Some(tenant_id) = auth.tenant_id.as_deref() {
        inject_qdrant_tenant_scope(&mut cmd, &tenant_col, tenant_id);
        if matches!(cmd.action, Action::Search | Action::Scroll) {
            rewrite_tenant_scoped_qdrant_read_id_filters(&mut cmd, tenant_id);
        }
    }

    let collection = &cmd.table;
    let (must_conditions, should_groups) = split_filter_conditions(&cmd);
    ensure_qdrant_conditions_finite(&must_conditions)?;
    ensure_qdrant_condition_groups_finite(&should_groups)?;
    if matches!(cmd.action, Action::Search | Action::Scroll) {
        validate_qdrant_read_filters(&must_conditions, &should_groups)?;
    }

    // Extract limit from CageKind::Limit if present
    let limit_val = qdrant_limit_from_cmd(&cmd, state.config.max_result_rows)?;
    let response_projection = if matches!(cmd.action, Action::Search | Action::Scroll) {
        qdrant_response_projection_from_cmd(&cmd)?
    } else {
        None
    };

    match cmd.action {
        Action::Search => {
            // Use the dedicated vector field from the Qail AST
            let vector = cmd.vector.as_deref().ok_or_else(|| {
                ApiError::bad_request("MISSING_VECTOR", "Search requires a vector")
            })?;
            ensure_qdrant_vector_finite(vector)?;
            ensure_qdrant_score_threshold_finite(cmd.score_threshold)?;
            let search_request = qail_qdrant::encoder::SearchRequest {
                collection,
                vector,
                limit: limit_val,
                score_threshold: cmd.score_threshold,
                vector_name: cmd.vector_name.as_deref(),
                with_vectors: qdrant_should_request_vectors(&cmd, response_projection.as_ref()),
            };
            let results = if must_conditions.is_empty() && should_groups.is_empty() {
                conn.search_with_request(search_request)
                    .await
                    .map_err(|e| qdrant_err(e, "search"))?
            } else {
                conn.search_filtered_grouped_cages(search_request, &must_conditions, &should_groups)
                    .await
                    .map_err(|e| qdrant_err(e, "search"))?
            };

            if let Some(tenant_id) = auth.tenant_id.as_deref() {
                verify_qdrant_points_tenant_boundary(
                    &results,
                    tenant_id,
                    &tenant_col,
                    collection,
                    "qdrant_search",
                )?;
            }
            let rows = qdrant_points_to_json(&results, response_projection.as_ref());
            let count = rows.len();

            Ok(Json(QueryResponse {
                rows,
                count,
                metadata: None,
            }))
        }

        Action::Scroll => {
            let scroll_limit = qdrant_scroll_limit_from_cmd(&cmd, state.config.max_result_rows)?;
            let scroll_offset = qdrant_scroll_offset_from_cmd(&cmd)?;
            let result = if must_conditions.is_empty() && should_groups.is_empty() {
                conn.scroll(
                    collection,
                    scroll_limit,
                    scroll_offset.as_ref(),
                    qdrant_should_request_vectors(&cmd, response_projection.as_ref()),
                )
                .await
                .map_err(|e| qdrant_err(e, "scroll"))?
            } else {
                conn.scroll_filtered_grouped_cages(
                    collection,
                    scroll_limit,
                    scroll_offset.as_ref(),
                    qdrant_should_request_vectors(&cmd, response_projection.as_ref()),
                    &must_conditions,
                    &should_groups,
                )
                .await
                .map_err(|e| qdrant_err(e, "scroll"))?
            };

            if let Some(tenant_id) = auth.tenant_id.as_deref() {
                verify_qdrant_points_tenant_boundary(
                    &result.points,
                    tenant_id,
                    &tenant_col,
                    collection,
                    "qdrant_scroll",
                )?;
            }
            let rows = qdrant_points_to_json(&result.points, response_projection.as_ref());
            let count = rows.len();

            Ok(Json(QueryResponse {
                rows,
                count,
                metadata: qdrant_scroll_metadata(result.next_offset.as_ref()),
            }))
        }

        Action::Upsert => {
            let upsert_filter_cages = qdrant_upsert_filter_cages(&cmd);
            validate_qdrant_upsert_filter_cages(&upsert_filter_cages)?;
            let create_policy_filter_cages = state
                .policy_engine
                .filter_cages_for_operation(auth, collection, crate::policy::OperationType::Create)
                .map_err(|e| ApiError::with_code("POLICY_DENIED", e.to_string()))?;
            let update_policy_filter_cages = state
                .policy_engine
                .filter_cages_for_operation(auth, collection, crate::policy::OperationType::Update)
                .map_err(|e| ApiError::with_code("POLICY_DENIED", e.to_string()))?;
            let request_filter_cages =
                qdrant_request_filter_cages(&upsert_filter_cages, &update_policy_filter_cages);
            let initial_vector = cmd.vector.take();
            let mut point = extract_upsert_point_with_filter_fallback(
                &cmd,
                initial_vector,
                &request_filter_cages,
            )?;
            if let Some(tenant_id) = auth.tenant_id.as_deref() {
                prepare_tenant_scoped_qdrant_upsert_point(&mut point, tenant_id, &tenant_col);
            }

            if auth.tenant_id.is_some()
                || qdrant_upsert_filter_cages_have_enforceable_conditions(&request_filter_cages)?
                || !create_policy_filter_cages.is_empty()
                || !update_policy_filter_cages.is_empty()
            {
                let with_vectors = qdrant_upsert_filter_cages_need_vectors(&request_filter_cages)?
                    || qdrant_upsert_filter_cages_need_vectors(&create_policy_filter_cages)?
                    || qdrant_upsert_filter_cages_need_vectors(&update_policy_filter_cages)?;
                let existing = conn
                    .get_points(collection, std::slice::from_ref(&point.id), with_vectors)
                    .await
                    .map_err(|e| qdrant_err(e, "get_points"))?;
                if let Some(tenant_id) = auth.tenant_id.as_deref() {
                    verify_existing_qdrant_points_tenant_boundary(
                        &existing,
                        tenant_id,
                        &tenant_col,
                        collection,
                    )?;
                }

                if existing.is_empty() {
                    enforce_qdrant_upsert_outgoing_filters(
                        &point,
                        &request_filter_cages,
                        &create_policy_filter_cages,
                        &update_policy_filter_cages,
                        collection,
                        true,
                    )?;
                } else {
                    for existing_point in &existing {
                        let existing_view = QdrantUpsertPointView {
                            id: &existing_point.id,
                            vector: existing_point.vector.as_deref(),
                            payload: &existing_point.payload,
                        };
                        enforce_qdrant_upsert_point_filters(
                            existing_view,
                            &request_filter_cages,
                            collection,
                            "existing",
                        )?;
                        enforce_qdrant_upsert_point_filters(
                            existing_view,
                            &update_policy_filter_cages,
                            collection,
                            "update_policy",
                        )?;
                    }
                    enforce_qdrant_upsert_outgoing_filters(
                        &point,
                        &request_filter_cages,
                        &create_policy_filter_cages,
                        &update_policy_filter_cages,
                        collection,
                        false,
                    )?;
                }
            }
            conn.upsert(collection, &[point], false)
                .await
                .map_err(|e| qdrant_err(e, "upsert"))?;

            Ok(Json(QueryResponse {
                rows: vec![serde_json::json!({"status": "upsert_ok", "collection": collection})],
                count: 1,
                metadata: None,
            }))
        }

        Action::CreateCollection => {
            let vector_size = cmd.vector_size.ok_or_else(|| {
                ApiError::bad_request(
                    "MISSING_VECTOR_SIZE",
                    "CreateCollection requires vector_size",
                )
            })?;
            ensure_qdrant_vector_size(vector_size)?;
            let distance = match cmd.distance.unwrap_or(CoreDistance::Cosine) {
                CoreDistance::Cosine => qail_qdrant::Distance::Cosine,
                CoreDistance::Euclid => qail_qdrant::Distance::Euclidean,
                CoreDistance::Dot => qail_qdrant::Distance::Dot,
            };
            let on_disk = cmd.on_disk.unwrap_or(false);

            conn.create_collection(collection, vector_size, distance, on_disk)
                .await
                .map_err(|e| qdrant_err(e, "create_collection"))?;

            Ok(Json(QueryResponse {
                rows: vec![
                    serde_json::json!({"status": "create_collection_ok", "collection": collection}),
                ],
                count: 1,
                metadata: None,
            }))
        }

        Action::DeleteCollection => {
            conn.delete_collection(collection)
                .await
                .map_err(|e| qdrant_err(e, "delete_collection"))?;

            Ok(Json(QueryResponse {
                rows: vec![
                    serde_json::json!({"status": "delete_collection_ok", "collection": collection}),
                ],
                count: 1,
                metadata: None,
            }))
        }

        _ => Err(ApiError::bad_request(
            "UNSUPPORTED_ACTION",
            format!("Unsupported Qdrant action: {:?}", cmd.action),
        )),
    }
}

fn ensure_qdrant_collection_management_allowed(
    auth: &crate::auth::AuthContext,
    action: &qail_core::ast::Action,
) -> Result<(), ApiError> {
    if matches!(
        action,
        qail_core::ast::Action::CreateCollection | qail_core::ast::Action::DeleteCollection
    ) && !auth.is_platform_admin()
    {
        return Err(ApiError::forbidden(
            "Platform administrator role required for Qdrant collection management",
        ));
    }
    Ok(())
}

fn inject_qdrant_tenant_scope(cmd: &mut qail_core::ast::Qail, tenant_col: &str, tenant_id: &str) {
    use qail_core::ast::{Action, Cage, CageKind, Condition, Expr, LogicalOp, Operator, Value};

    let condition = Condition {
        left: Expr::Named(tenant_col.to_string()),
        op: Operator::Eq,
        value: Value::String(tenant_id.to_string()),
        is_array_unnest: false,
    };

