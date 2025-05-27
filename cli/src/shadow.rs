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
