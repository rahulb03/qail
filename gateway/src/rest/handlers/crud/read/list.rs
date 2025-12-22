use super::*;

fn rest_list_cache_key(
    tenant: &str,
    table_name: &str,
    auth: &crate::auth::AuthContext,
    uri: &axum::http::Uri,
    cmd: &qail_core::ast::Qail,
) -> String {
    let mut digest = crate::cache::CacheKeyDigest::new("qail:rest-list-cache:v2");
    digest.field(tenant.as_bytes());
    digest.field(table_name.as_bytes());
    digest.field(auth.user_id.as_bytes());
    digest.field(auth.role.as_bytes());
    digest.field(uri.to_string().as_bytes());
    digest.qail(cmd);

    let mut claims: Vec<_> = auth.claims.iter().collect();
    claims.sort_by_key(|(left, _)| *left);
    digest.field(&(claims.len() as u64).to_le_bytes());
    for (key, value) in claims {
        digest.field(key.as_bytes());
        digest.field(crate::auth::canonical_json_value(value).as_bytes());
    }

    format!("rest:{}:{}:{}", tenant, table_name, digest.finish_hex())
}

fn encode_ndjson_rows(data: &[Value]) -> Result<String, ApiError> {
    let mut body = String::new();
    for row in data {
        let line = serde_json::to_string(row)
            .map_err(|e| ApiError::internal(format!("NDJSON row serialization failed: {}", e)))?;
        body.push_str(&line);
        body.push('\n');
    }
    Ok(body)
}

fn attach_rest_list_debug_headers(
    response: &mut Response,
    debug: bool,
    table_name: &str,
    cmd: &qail_core::ast::Qail,
) {
    if !debug {
        return;
    }

    let hdrs = response.headers_mut();
    if let Ok(val) = HeaderValue::from_str(&debug_sql(cmd)) {
        hdrs.insert("x-qail-sql", val);
    }
    if let Ok(val) = HeaderValue::from_str(table_name) {
        hdrs.insert("x-qail-table", val);
    }
}

/// `ExplainCache` keys are `u64`, so this is the SHA-256 prefix of the AST and
/// auth scope; `to_sql()` would merge commands whose SQL preview drops a clause.
fn rest_explain_cache_shape_hash(
    cmd: &qail_core::ast::Qail,
    auth: &crate::auth::AuthContext,
) -> u64 {
    let mut digest = crate::cache::CacheKeyDigest::new("qail:rest-explain-cache:v2");
    digest.qail(cmd);
    digest.field(auth.transaction_scope_fingerprint().as_bytes());
    digest.finish_u64()
}

fn projection_json_column_name(expr: &Expr) -> Result<Option<String>, ApiError> {
    match expr {
        Expr::Star => Ok(None),
        Expr::Named(name) => {
            let name = name.trim();
            if name == "*" || name.ends_with(".*") {
                return Ok(None);
            }
            if !crate::rest::filters::is_safe_identifier(name) {
                return Err(ApiError::forbidden(format!(
                    "Branch overlay projection cannot be safely enforced for projection '{}'",
                    name
                )));
            }
            Ok(name
                .rsplit('.')
                .next()
                .filter(|column| !column.is_empty())
                .map(str::to_string))
        }
        other => Err(ApiError::forbidden(format!(
            "Branch overlay projection cannot be safely enforced for expression {:?}",
            other
        ))),
    }
}

pub(super) fn branch_projection_columns_from_cmd(
    cmd: &qail_core::ast::Qail,
) -> Result<Option<Vec<String>>, ApiError> {
    if cmd.columns.is_empty() {
        return Ok(None);
    }

    let mut selected = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for expr in &cmd.columns {
        let Some(column) = projection_json_column_name(expr)? else {
            return Ok(None);
        };
        if seen.insert(column.clone()) {
            selected.push(column);
        }
    }

    if selected.is_empty() {
        return Ok(None);
    }

    Ok(Some(selected))
}

pub(super) fn branch_policy_filter_cages_from(
    cmd: &qail_core::ast::Qail,
    start: usize,
) -> Vec<qail_core::ast::Cage> {
    cmd.cages
        .iter()
        .skip(start)
        .filter(|cage| matches!(cage.kind, qail_core::ast::CageKind::Filter))
        .cloned()
        .collect()
}

fn policy_filter_json_column_name(
    condition: &qail_core::ast::Condition,
) -> Result<String, ApiError> {
    let column = policy_filter_column_name(condition)?;
    let column = column
        .rsplit('.')
        .next()
        .filter(|column| !column.is_empty())
        .ok_or_else(|| {
            ApiError::forbidden(
                "Branch overlay policy filter cannot be safely enforced for an empty column",
            )
        })?;
    if !crate::rest::filters::is_safe_identifier(column) {
        return Err(ApiError::forbidden(format!(
            "Branch overlay policy filter cannot be safely projected for column '{}'",
            column
        )));
    }
    Ok(column.to_string())
}

pub(super) fn ensure_branch_policy_filter_columns_projected(
    cmd: &mut qail_core::ast::Qail,
    cages: &[qail_core::ast::Cage],
) -> Result<(), ApiError> {
    if cmd.columns.is_empty() {
        return Ok(());
    }

    let mut existing = std::collections::HashSet::new();
    for expr in &cmd.columns {
        let Some(column) = projection_json_column_name(expr)? else {
            return Ok(());
        };
        existing.insert(column);
    }

    let mut to_append = Vec::new();
    for cage in cages {
        for condition in &cage.conditions {
            let column = policy_filter_json_column_name(condition)?;
            if existing.insert(column.clone()) {
                to_append.push(Expr::Named(column));
            }
        }
    }
    cmd.columns.extend(to_append);
    Ok(())
}

struct BranchReplayProjectionInput<'a> {
    filters: &'a [(String, Operator, QailValue)],
    policy_filter_cages: &'a [qail_core::ast::Cage],
    search: Option<&'a str>,
    search_columns: Option<&'a str>,
    sort: Option<&'a str>,
    default_sort_column: &'a str,
    distinct_columns: &'a [String],
    pk_column: &'a str,
    table_name: &'a str,
    has_joins: bool,
}

fn branch_replay_base_column_name(column: &str, table_name: &str) -> Result<String, ApiError> {
    if !crate::rest::filters::is_safe_identifier(column) {
        return Err(ApiError::forbidden(format!(
            "Branch overlay replay cannot safely project column '{}'",
            column
        )));
    }

    let Some((qualifier, column_name)) = column.rsplit_once('.') else {
        return Ok(column.to_string());
    };

    if qualifier != table_name {
        return Err(ApiError::forbidden(format!(
            "Branch overlay replay cannot safely enforce related-table column '{}'",
            column
        )));
    }

    if column_name.is_empty() {
        return Err(ApiError::forbidden(
            "Branch overlay replay cannot safely project an empty column",
        ));
    }
    Ok(column_name.to_string())
}

fn branch_replay_projection_expr(column: &str, input: &BranchReplayProjectionInput<'_>) -> String {
    if input.has_joins && !column.contains('.') {
        format!("{}.{}", input.table_name, column)
    } else {
        column.to_string()
    }
}

fn ensure_branch_replay_columns_projected(
    cmd: &mut qail_core::ast::Qail,
    input: BranchReplayProjectionInput<'_>,
) -> Result<(), ApiError> {
    if cmd.columns.is_empty() {
        return Ok(());
    }

    let mut existing = std::collections::HashSet::new();
    for expr in &cmd.columns {
        let Some(column) = projection_json_column_name(expr)? else {
            return Ok(());
        };
        existing.insert(column);
    }

    let mut required = Vec::new();
    let mut seen_required = std::collections::HashSet::new();
    let mut push_required = |column: &str| -> Result<(), ApiError> {
        let base_column = branch_replay_base_column_name(column, input.table_name)?;
        if seen_required.insert(base_column.clone()) {
            required.push((base_column, column.to_string()));
        }
        Ok(())
    };

    push_required(input.pk_column)?;

    for (column, _, _) in input.filters {
        push_required(column)?;
    }

    for cage in input.policy_filter_cages {
        for condition in &cage.conditions {
            push_required(policy_filter_column_name(condition)?)?;
        }
    }

    if input.search.is_some() {
        let cols_input = input.search_columns.unwrap_or("name");
        for column in parse_identifier_csv(cols_input).map_err(ApiError::parse_error)? {
            push_required(&column)?;
        }
    }

    for sort_key in branch_sort_keys(input.sort, input.default_sort_column)? {
        push_required(&sort_key.column)?;
    }

    for column in input.distinct_columns {
        push_required(column)?;
    }

    let mut to_append = Vec::new();
    for (base_column, source_column) in required {
        if existing.insert(base_column) {
            to_append.push(Expr::Named(branch_replay_projection_expr(
                &source_column,
                &input,
            )));
        }
    }

    cmd.columns.extend(to_append);
    Ok(())
}

fn apply_list_distinct(
    mut cmd: qail_core::ast::Qail,
    distinct: Option<&str>,
    has_branch: bool,
) -> Result<(qail_core::ast::Qail, Vec<String>), String> {
    let Some(distinct) = distinct else {
        return Ok((cmd, Vec::new()));
    };

    let cols = parse_identifier_csv(distinct)?;
    if has_branch {
        return Ok((cmd, cols));
    }

    cmd = cmd.distinct_on(cols);
    Ok((cmd, Vec::new()))
}

fn nested_parent_key_column_for_relation(
    schema: &crate::schema::SchemaRegistry,
    table_name: &str,
    rel: &str,
) -> Result<String, ApiError> {
    if let Some((fk_col, _)) = schema.relation_for(table_name, rel) {
        return Ok(fk_col.to_string());
    }
    if let Some((_, ref_col)) = schema.relation_for(rel, table_name) {
        return Ok(ref_col.to_string());
    }
    Err(ApiError::parse_error(format!(
        "No relation between '{}' and '{}' for nested expansion",
        table_name, rel
    )))
}

fn projection_includes_json_column(
    cmd: &qail_core::ast::Qail,
    column: &str,
) -> Result<bool, ApiError> {
    if cmd.columns.is_empty() {
        return Ok(true);
    }

    for expr in &cmd.columns {
        let Some(projected) = projection_json_column_name(expr)? else {
            return Ok(true);
        };
        if projected == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ensure_nested_parent_key_columns_projected(
    cmd: &mut qail_core::ast::Qail,
    schema: &crate::schema::SchemaRegistry,
    table_name: &str,
    nested_rels: &[&str],
) -> Result<Vec<String>, ApiError> {
    let mut strip_after_expand = Vec::new();

    for rel in nested_rels {
        let column = nested_parent_key_column_for_relation(schema, table_name, rel)?;
        if projection_includes_json_column(cmd, &column)? {
            continue;
        }

        let projection = if cmd.joins.is_empty() {
            column.clone()
        } else {
            format!("{}.{}", table_name, column)
        };
        cmd.columns.push(Expr::Named(projection));
        strip_after_expand.push(column);
    }

    Ok(strip_after_expand)
}

fn split_expand_relations(
    expand: &str,
    max_expand_depth: usize,
) -> Result<(Vec<&str>, Vec<&str>), ApiError> {
    parse_expand_relations(expand, max_expand_depth).map_err(ApiError::parse_error)
}

pub(crate) async fn list_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Query(params): Query<ListParams>,
    request: axum::extract::Request,
) -> Result<Response, ApiError> {
    let table_name =
        extract_table_name(request.uri()).ok_or_else(|| ApiError::not_found("table"))?;
    check_table_not_blocked(&state, &table_name)?;

    let table = state
        .schema
        .table(&table_name)
        .ok_or_else(|| ApiError::not_found(&table_name))?;

    let auth = authenticate_request(state.as_ref(), &headers).await?;
    let tenant_scope =
        crate::rest::tenant_scope_filter_for_table(state.as_ref(), &auth, &table_name);
    let tenant_scope_column = tenant_scope.as_ref().map(|(col, _)| col.as_str());
    let branch_ctx = extract_branch_from_headers(&headers)?;
    if branch_ctx.branch_name().is_some() && !auth.can_use_branching() {
        return Err(ApiError::forbidden(
            "Platform administrator role required for branch overlay reads",
        ));
    }
    let has_branch = branch_ctx.branch_name().is_some();
    let mut strip_nested_parent_key_columns = Vec::new();

    // Build Qail AST
    let (limit, offset) = params
        .bounded_limit_offset(state.config.max_result_rows)
        .map_err(ApiError::parse_error)?;

    let mut cmd = qail_core::ast::Qail::get(&table_name);
    let mut strip_tenant_scope_column = false;

    // Column selection
    if let Some(ref select) = params.select {
        let mut cols =
