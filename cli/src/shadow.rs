//! Shadow Database (Blue-Green) Migrations
//!
//! Provides zero-downtime migration capabilities by:
//! 1. Creating a shadow database with new schema
//! 2. Syncing data from primary to shadow
//! 3. Validating shadow before switch
//! 4. Promoting shadow to primary or aborting
//!
//! This is Phase 3 of the data-safe migration system.

use crate::colors::*;
use anyhow::{Result, anyhow};
use qail_core::ast::{Action, Constraint, Expr, JoinKind, Qail};
use qail_pg::driver::PgDriver;

use crate::introspection::{
    IntrospectedConstraintIdentity, IntrospectedForeignKey, IntrospectedForeignKeyReference,
    IntrospectedKeyColumn, IntrospectedUniqueConstraint, fetch_constraint_catalog,
    fetch_nulls_not_distinct_indexes, introspect_temporal_constraints,
    introspected_column_generation, is_simple_index_column, is_trivial_not_null_check,
    is_unique_index_definition, mark_period_foreign_key, parse_check_expr, parse_index_parts,
    parse_pg_constraint_fk_action, resolve_introspected_foreign_key,
    resolve_introspected_unique_constraint, resolve_qualified_introspected_foreign_key,
    server_version_num, sort_introspected_key_columns, sort_qualified_introspected_key_columns,
    table_hierarchy_cmd, table_hierarchy_marker, unique_constraint_with_nulls_not_distinct,
};
use crate::util::{parse_pg_url, redact_url};

fn required_shadow_metadata_string(
    row: &qail_pg::PgRow,
    idx: usize,
    label: &str,
) -> Result<String> {
    row.get_string(idx)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("Invalid shadow introspection metadata: missing {}", label))
}

fn required_shadow_metadata_i32(row: &qail_pg::PgRow, idx: usize, label: &str) -> Result<i32> {
    let value = required_shadow_metadata_string(row, idx, label)?;
    value
        .parse::<i32>()
        .map_err(|_| anyhow!("Invalid shadow introspection metadata: malformed {}", label))
}

fn parse_pg_attnum_array(raw: &str, label: &str) -> Result<Vec<i32>> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(anyhow!(
            "Invalid shadow introspection metadata: malformed {}",
            label
        ));
    };
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    inner
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<i32>()
                .map_err(|_| anyhow!("Invalid shadow introspection metadata: malformed {}", label))
        })
        .collect()
}

/// Ordinary and partitioned tables, matching pull: a partitioned parent has its
/// own ENABLE/FORCE flags.
fn public_rls_status_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_class")
        .columns(["relname", "relrowsecurity", "relforcerowsecurity"])
        .filter(
            "relkind",
            qail_core::ast::Operator::In,
            qail_core::ast::Value::Array(vec![
                qail_core::ast::Value::String("r".into()),
                qail_core::ast::Value::String("p".into()),
            ]),
        )
        .filter(
            "relnamespace",
            qail_core::ast::Operator::Eq,
            public_namespace_oid,
        )
}

/// Shadow database state
#[derive(Debug, Clone)]
pub struct ShadowState {
    /// Primary database URL
    pub primary_url: String,
    /// Shadow database name (derived from primary)
    pub shadow_name: String,
    /// Shadow database URL
    pub shadow_url: String,
    pub is_ready: bool,
    pub tables_synced: u64,
    pub rows_synced: u64,
}

impl ShadowState {
    pub fn new(primary_url: &str) -> Result<Self> {
        let (host, port, user, _password, database) = parse_pg_url(primary_url)?;
        let shadow_name = format!("{}_shadow", database);

        let shadow_url = format!("postgres://{}@{}:{}/{}", user, host, port, shadow_name);
        let primary_url = redact_url(primary_url);

        Ok(Self {
            primary_url,
            shadow_name,
            shadow_url,
            is_ready: false,
            tables_synced: 0,
            rows_synced: 0,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Shadow State Persistence
// ─────────────────────────────────────────────────────────────────────────────

/// Ensure _qail_shadow_state table exists in primary database
async fn ensure_shadow_state_table(driver: &mut PgDriver) -> Result<()> {
    let exists_cmd = Qail::get("information_schema.tables")
        .column_expr(crate::util::qail_exists_projection())
        .where_eq("table_schema", "public")
        .where_eq("table_name", "_qail_shadow_state")
        .limit(1);
    let exists = driver
        .fetch_all(&exists_cmd)
        .await
        .map_err(|e| anyhow!("Failed to check shadow state table: {}", e))?;

    if exists.is_empty() {
        let create_cmd = Qail {
            action: Action::Make,
            table: "_qail_shadow_state".to_string(),
            columns: vec![
                Expr::Def {
                    name: "id".to_string(),
                    data_type: "serial".to_string(),
                    constraints: vec![Constraint::PrimaryKey],
                },
                Expr::Def {
                    name: "shadow_name".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![],
                },
                Expr::Def {
                    name: "primary_url".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![],
                },
                Expr::Def {
                    name: "diff_cmds".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![],
                },
                Expr::Def {
                    name: "diff_checksum".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![Constraint::Nullable],
                },
                Expr::Def {
                    name: "old_schema_path".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![Constraint::Nullable],
                },
                Expr::Def {
                    name: "new_schema_path".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![Constraint::Nullable],
                },
                Expr::Def {
                    name: "created_at".to_string(),
                    data_type: "timestamptz".to_string(),
                    constraints: vec![
                        Constraint::Nullable,
                        Constraint::Default("now()".to_string()),
                    ],
                },
                Expr::Def {
                    name: "status".to_string(),
                    data_type: "text".to_string(),
                    constraints: vec![
                        Constraint::Nullable,
                        Constraint::Default("'pending'".to_string()),
                    ],
                },
            ],
            ..Default::default()
        };
        driver
            .execute(&create_cmd)
            .await
            .map_err(|e| anyhow!("Failed to create shadow state table: {}", e))?;
    }
    Ok(())
}

/// Stable checksum for a migration command sequence.
pub fn diff_cmds_checksum(diff_cmds: &[Qail]) -> String {
    crate::migrations::stable_cmds_checksum(diff_cmds)
}

fn persisted_primary_url(state: &ShadowState) -> String {
    redact_url(&state.primary_url)
}

fn loaded_shadow_state(shadow_name: String, primary_url: String) -> ShadowState {
    ShadowState {
        primary_url: redact_url(&primary_url),
        shadow_name,
        shadow_url: String::new(), // Will be reconstructed by caller-supplied URLs when needed
        is_ready: true,
        tables_synced: 0,
        rows_synced: 0,
    }
}

/// Save shadow state to _qail_shadow_state table (for promote/abort recovery)
async fn save_shadow_state(
    driver: &mut PgDriver,
    state: &ShadowState,
    diff_cmds: &[Qail],
    old_path: &str,
    new_path: &str,
) -> Result<()> {
    ensure_shadow_state_table(driver).await?;

    // Serialize diff commands as QAIL wire text (serde-free for AST).
    let diff_json = qail_core::wire::encode_cmds_text(diff_cmds);
    let diff_checksum = diff_cmds_checksum(diff_cmds);

    // Clear any existing pending state
    let clear_cmd = Qail::del("_qail_shadow_state").in_vals("status", ["pending", "verified"]);
    let _ = driver.execute(&clear_cmd).await;

    // Insert new state
    let insert_cmd = Qail::add("_qail_shadow_state")
        .set_value("shadow_name", state.shadow_name.as_str())
        .set_value("primary_url", persisted_primary_url(state))
        .set_value("diff_cmds", diff_json)
        .set_value("diff_checksum", diff_checksum)
        .set_value("old_schema_path", old_path)
        .set_value("new_schema_path", new_path)
        .set_value("status", "verified");
    driver
        .execute(&insert_cmd)
        .await
        .map_err(|e| anyhow!("Failed to save shadow state: {}", e))?;

    Ok(())
}

/// Load pending shadow state from _qail_shadow_state table
async fn load_shadow_state(driver: &mut PgDriver) -> Result<Option<(ShadowState, Vec<Qail>)>> {
    ensure_shadow_state_table(driver).await?;

    let cmd_verified = Qail::get("_qail_shadow_state")
        .columns(["shadow_name", "primary_url", "diff_cmds"])
        .filter("status", qail_core::ast::Operator::Eq, "verified")
        .limit(1);

    let mut rows = driver
        .fetch_all(&cmd_verified)
        .await
        .map_err(|e| anyhow!("Failed to load shadow state: {}", e))?;

    if rows.is_empty() {
        let cmd_pending = Qail::get("_qail_shadow_state")
            .columns(["shadow_name", "primary_url", "diff_cmds"])
            .filter("status", qail_core::ast::Operator::Eq, "pending")
            .limit(1);
        rows = driver
            .fetch_all(&cmd_pending)
            .await
            .map_err(|e| anyhow!("Failed to load shadow state: {}", e))?;
    }

    if rows.is_empty() {
        return Ok(None);
    }

    let row = &rows[0];
    let shadow_name = row
        .get_string(0)
        .ok_or_else(|| anyhow!("Missing shadow_name"))?;
    let primary_url = row
        .get_string(1)
        .ok_or_else(|| anyhow!("Missing primary_url"))?;
    let diff_json = row
        .get_string(2)
        .ok_or_else(|| anyhow!("Missing diff_cmds"))?;

    let diff_cmds = qail_core::wire::decode_cmds_text(&diff_json)
        .map_err(|e| anyhow!("Failed to decode diff commands: {}", e))?;

    let state = loaded_shadow_state(shadow_name, primary_url);

    Ok(Some((state, diff_cmds)))
}

/// Update shadow state status (pending → promoted/aborted)
async fn update_shadow_state_status(driver: &mut PgDriver, new_status: &str) -> Result<()> {
    let sql = Qail::set("_qail_shadow_state")
        .set_value("status", new_status)
        .in_vals("status", ["pending", "verified"]);
    driver
        .execute(&sql)
        .await
        .map_err(|e| anyhow!("Failed to update shadow state: {}", e))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn shadow_state_new_redacts_primary_url_and_omits_shadow_password() {
        let state = ShadowState::new("postgres://admin:s3cret@db.example.com:5432/app").unwrap();

        assert_eq!(
            state.primary_url,
            "postgres://admin:***@db.example.com:5432/app"
        );
        assert!(!state.primary_url.contains("s3cret"));
        assert_eq!(
            state.shadow_url,
            "postgres://admin@db.example.com:5432/app_shadow"
        );
        assert!(!state.shadow_url.contains("s3cret"));
    }

    #[test]
    fn persisted_primary_url_redacts_raw_state_url() {
        let state = ShadowState {
            primary_url: "postgres://admin:s3cret@db.example.com:5432/app".to_string(),
            shadow_name: "app_shadow".to_string(),
            shadow_url: "postgres://admin:s3cret@db.example.com:5432/app_shadow".to_string(),
            is_ready: false,
            tables_synced: 0,
            rows_synced: 0,
        };

        let persisted = persisted_primary_url(&state);

        assert_eq!(persisted, "postgres://admin:***@db.example.com:5432/app");
        assert!(!persisted.contains("s3cret"));
    }

    #[test]
    fn loaded_shadow_state_redacts_legacy_raw_primary_url() {
        let state = loaded_shadow_state(
            "app_shadow".to_string(),
            "postgres://admin:s3cret@db.example.com:5432/app".to_string(),
        );

        assert_eq!(
            state.primary_url,
            "postgres://admin:***@db.example.com:5432/app"
        );
        assert!(!state.primary_url.contains("s3cret"));
    }

    #[test]
    fn passwordless_primary_url_remains_readable() {
        let state = ShadowState::new("postgres://admin@db.example.com:5432/app").unwrap();

        assert_eq!(
            state.primary_url,
            "postgres://admin@db.example.com:5432/app"
        );
    }

    #[test]
    fn extract_index_columns_ignores_partial_predicate_parentheses() {
        let def = "CREATE INDEX idx_docs_expr ON documents USING btree (regexp_replace(title, ')', '', 'g'), lower(slug)) WHERE (notes <> 'keep WHERE literal')";

        assert_eq!(
            parse_index_parts(def).0,
            vec![
                "regexp_replace(title, ')', '', 'g')".to_string(),
                "lower(slug)".to_string()
            ]
        );
    }

    #[test]
    fn pg_indexdef_preserves_expression_method_and_partial_predicate() {
        let index = index_from_pg_indexdef(
            "idx_ai_knowledge_base_keywords".to_string(),
            "ai_knowledge_base".to_string(),
            "CREATE INDEX idx_ai_knowledge_base_keywords ON ai_knowledge_base USING gin (keywords)"
                .to_string(),
        );

        assert_eq!(index.columns, vec!["keywords".to_string()]);
        assert!(index.expressions.is_empty());
        assert_eq!(index.method, qail_core::migrate::IndexMethod::Gin);
        assert!(index.where_clause.is_none());

        let expression_index = index_from_pg_indexdef(
            "users_email_unique_ci".to_string(),
            "users".to_string(),
            "CREATE UNIQUE INDEX users_email_unique_ci ON users USING btree (lower((email)::text))"
                .to_string(),
        );

        assert!(expression_index.columns.is_empty());
        assert_eq!(
            expression_index.expressions,
            vec!["lower((email)::text)".to_string()]
        );
        assert!(expression_index.unique);

        let partial_index = index_from_pg_indexdef(
            "audit_log_session".to_string(),
            "audit_log".to_string(),
            "CREATE INDEX audit_log_session ON audit_log USING btree (impersonation_session_id) WHERE (impersonation_session_id IS NOT NULL)"
                .to_string(),
        );

        assert!(
            matches!(
                partial_index.where_clause.as_ref(),
                Some(CheckExpr::Sql(sql)) if sql == "(impersonation_session_id IS NOT NULL)"
            ),
            "unexpected predicate: {:?}",
            partial_index.where_clause
        );

        let ordered_index = index_from_pg_indexdef(
            "audit_log_tenant_ts".to_string(),
            "audit_log".to_string(),
            "CREATE INDEX audit_log_tenant_ts ON audit_log USING btree (tenant_id, recorded_at DESC)"
                .to_string(),
        );

        assert_eq!(
            ordered_index.columns,
            vec!["tenant_id".to_string(), "recorded_at DESC".to_string()]
        );
        assert!(ordered_index.expressions.is_empty());

        let quoted_index = index_from_pg_indexdef(
            "idx_popular_tickets_active_position".to_string(),
            "popular_tickets".to_string(),
            "CREATE INDEX idx_popular_tickets_active_position ON popular_tickets USING btree (is_active, \"position\")"
                .to_string(),
        );

        assert_eq!(
            quoted_index.columns,
            vec!["is_active".to_string(), "\"position\"".to_string()]
        );
        assert!(quoted_index.expressions.is_empty());

        let covering_index = index_from_pg_indexdef(
            "idx_orders_cover".to_string(),
            "orders".to_string(),
            "CREATE INDEX idx_orders_cover ON orders USING btree (tenant_id) INCLUDE (status, total_cents)"
                .to_string(),
        );
