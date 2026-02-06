//! Database Schema Introspection
//!
//! Extracts schema from live databases into QAIL format.
//! Uses purely AST-native queries via `Qail::get()` — zero raw SQL.

use crate::colors::*;
use anyhow::{Result, anyhow};
use qail_core::ast::{Condition, Expr, JoinKind, Operator, Qail, Value};
use qail_core::migrate::policy::{PolicyPermissiveness, PolicyTarget, RlsPolicy};
use qail_core::migrate::schema::TemporalKey;
use qail_core::migrate::schema::{Deferrable, ExclusionConstraint, FkAction, ForeignKeyOptions};
use qail_core::migrate::schema::{Grant, Privilege, SchemaFunctionDef, SchemaTriggerDef, ViewDef};
use qail_core::migrate::{
    CheckConstraint, Column, ForeignKey, Generated, Index, MultiColumnForeignKey, Schema, Table,
    to_qail_string,
};
use qail_pg::driver::PgDriver;

use crate::util::{parse_pg_url, redact_url};

/// One parsed entry of a Postgres `aclitem[]`, rendered as
/// `grantee=privileges/grantor` (an empty grantee means `PUBLIC`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AclEntry {
    /// Role receiving the privileges; `None` for `PUBLIC`.
    pub grantee: Option<String>,
    /// Raw privilege letters, grant-option markers stripped.
    pub letters: String,
    /// Any privilege carried `WITH GRANT OPTION` (a `*` suffix).
    pub has_grant_option: bool,
}

/// Split a `relacl` text rendering into its entries.
///
/// Postgres renders the array as `{alice=arwd/bob,=r/bob}`. Role names may be
/// double-quoted when they need it, and a quoted name can itself contain a
/// comma or an `=`, so this walks the string rather than splitting on
/// punctuation.
pub(crate) fn parse_acl_array(raw: &str) -> Vec<AclEntry> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .map(str::trim)
    else {
        return Vec::new();
    };
    if inner.is_empty() {
        return Vec::new();
    }

    // Single pass: split on commas outside double quotes, and remember where
    // the `=` separator was. The split point has to be recorded DURING the scan
    // — once the quotes are stripped, a `=` inside a quoted role name is
    // indistinguishable from the separator, and searching afterwards would cut
    // the name in half.
    let mut items: Vec<(String, Option<usize>)> = Vec::new();
    let mut current = String::new();
    let mut eq_at: Option<usize> = None;
    let mut in_quotes = false;
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                // Escaped character inside a quoted name — take it verbatim.
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                items.push((std::mem::take(&mut current), eq_at.take()));
            }
            '=' if !in_quotes && eq_at.is_none() => {
                eq_at = Some(current.len());
                current.push(ch);
            }
            _ => current.push(ch),
        }
    }
    items.push((current, eq_at));

    items
        .into_iter()
        .filter_map(|(item, eq_at)| {
            if item.trim().is_empty() {
                return None;
            }
            // `grantee=privs/grantor`; the grantor half is not modelled.
            let eq_at = eq_at?;
            let grantee = item[..eq_at].trim();
            let privs = item[eq_at + 1..].split('/').next().unwrap_or("");
            Some(AclEntry {
                grantee: (!grantee.is_empty()).then(|| grantee.to_string()),
                letters: privs.replace('*', ""),
                has_grant_option: privs.contains('*'),
            })
        })
        .collect()
}

/// Map Postgres privilege letters onto the modelled [`Privilege`] set.
///
/// Returns `All` when the letters cover every privilege the relation kind can
/// carry, so a fully-granted table round-trips as `grant all` rather than an
/// enumeration that would drift the moment Postgres adds a privilege letter
/// (as 17 did with MAINTAIN).
///
/// Letters with no modelled equivalent — TRUNCATE, REFERENCES, TRIGGER,
/// MAINTAIN — are reported separately rather than dropped, because a silently
/// narrowed grant is exactly the kind of schema drift that looks fine until
/// production denies a query.
pub(crate) fn privileges_from_acl_letters(
    letters: &str,
    relkind: &str,
) -> (Vec<Privilege>, Vec<char>) {
    // Full privilege sets per relation kind (PostgreSQL 17+).
    let full: &str = match relkind {
        "S" => "rwU",
        _ => "arwdDxtm",
    };
    let present: std::collections::BTreeSet<char> = letters.chars().collect();
    if full.chars().all(|c| present.contains(&c)) {
        return (vec![Privilege::All], Vec::new());
    }

    let mut privileges = Vec::new();
    let mut unmodelled = Vec::new();
    for ch in letters.chars() {
        match ch {
            'r' => privileges.push(Privilege::Select),
            'a' => privileges.push(Privilege::Insert),
            'w' => privileges.push(Privilege::Update),
            'd' => privileges.push(Privilege::Delete),
            'U' => privileges.push(Privilege::Usage),
            'X' => privileges.push(Privilege::Execute),
            other => unmodelled.push(other),
        }
    }
    (privileges, unmodelled)
}

fn parse_required_i32(raw: Option<String>, label: &str) -> Result<i32> {
    let raw = raw.ok_or_else(|| anyhow!("Missing {label}"))?;
    raw.trim()
        .parse::<i32>()
        .map_err(|e| anyhow!("Invalid {label} {:?}: {}", raw, e))
}

fn parse_pg_attnum_array(raw: &str, label: &str) -> Result<Vec<i32>> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(anyhow!("Invalid {label} {:?}", raw));
    };
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    inner
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<i32>()
                .map_err(|e| anyhow!("Invalid {label} {:?}: {}", raw, e))
        })
        .collect()
}

/// Ordinary and partitioned tables: a partitioned parent carries its own
/// ENABLE/FORCE flags, independent of its partitions'.
fn public_rls_status_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_class")
        .columns(["relname", "relrowsecurity", "relforcerowsecurity"])
        .filter(
            "relkind",
            Operator::In,
            Value::Array(vec![Value::String("r".into()), Value::String("p".into())]),
        )
        .filter("relnamespace", Operator::Eq, public_namespace_oid)
}

fn join_column_eq(left: &str, right: &str) -> Condition {
    Condition {
        left: Expr::Named(left.to_string()),
        op: Operator::Eq,
        value: Value::Column(right.to_string()),
        is_array_unnest: false,
    }
}

fn join_int_eq(left: &str, value: i64) -> Condition {
    Condition {
        left: Expr::Named(left.to_string()),
        op: Operator::Eq,
        value: Value::Int(value),
        is_array_unnest: false,
    }
}

fn table_comment_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_class")
        .table_alias("c")
        .left_join_conds(
            "pg_catalog.pg_description d",
            vec![
                join_column_eq("d.objoid", "c.oid"),
                join_int_eq("d.objsubid", 0),
            ],
        )
        .columns(["c.relname", "c.relkind", "d.description"])
        .filter("c.relnamespace", Operator::Eq, public_namespace_oid)
}

fn column_comment_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_attribute")
        .table_alias("a")
        .join(
            JoinKind::Inner,
            "pg_catalog.pg_class c",
            "a.attrelid",
            "c.oid",
        )
        .left_join_conds(
            "pg_catalog.pg_description d",
            vec![
                join_column_eq("d.objoid", "c.oid"),
                join_column_eq("d.objsubid", "a.attnum"),
            ],
        )
        .columns([
            "c.relname",
            "a.attname",
            "a.attnum",
            "a.attisdropped",
            "d.description",
        ])
        .filter("c.relnamespace", Operator::Eq, public_namespace_oid)
}

fn function_comment_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_proc")
        .table_alias("p")
        .left_join_conds(
            "pg_catalog.pg_description d",
            vec![
                join_column_eq("d.objoid", "p.oid"),
                join_int_eq("d.objsubid", 0),
            ],
        )
        .columns_expr([
            Expr::Named("p.proname".to_string()),
            Expr::FunctionCall {
                name: "pg_catalog.pg_get_function_identity_arguments".to_string(),
                args: vec![Expr::Named("p.oid".to_string())],
                alias: None,
            },
            Expr::Named("d.description".to_string()),
        ])
        .filter("p.pronamespace", Operator::Eq, public_namespace_oid)
}

fn type_comment_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_type")
        .table_alias("t")
        .left_join_conds(
            "pg_catalog.pg_description d",
            vec![
                join_column_eq("d.objoid", "t.oid"),
                join_int_eq("d.objsubid", 0),
            ],
        )
        .columns(["t.typname", "d.description"])
        .filter("t.typnamespace", Operator::Eq, public_namespace_oid)
}

fn policy_comment_cmd(public_namespace_oid: String) -> Qail {
    Qail::get("pg_catalog.pg_policy")
        .table_alias("p")
        .join(
            JoinKind::Inner,
            "pg_catalog.pg_class c",
            "c.oid",
            "p.polrelid",
        )
        .left_join_conds(
            "pg_catalog.pg_description d",
            vec![
                join_column_eq("d.objoid", "p.oid"),
                join_int_eq("d.objsubid", 0),
            ],
        )
        .columns(["p.polname", "c.relname", "d.description"])
        .filter("c.relnamespace", Operator::Eq, public_namespace_oid)
}

#[derive(Debug, Clone)]
pub(crate) struct IntrospectedKeyColumn {
    pub table: String,
    pub column: String,
    ordinal_position: i32,
}

impl IntrospectedKeyColumn {
    pub(crate) fn new(table: String, column: String, ordinal_position: i32) -> Self {
        Self {
            table,
            column,
            ordinal_position,
        }
    }
}

pub(crate) enum IntrospectedForeignKey {
    Single {
        table: String,
        column: String,
        foreign_key: ForeignKey,
    },
    Multi {
        table: String,
        foreign_key: MultiColumnForeignKey,
    },
}

pub(crate) enum IntrospectedUniqueConstraint {
    Single { table: String, column: String },
    Multi(Box<Index>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct IntrospectedConstraintIdentity {
    pub table: String,
    pub name: String,
}

impl IntrospectedConstraintIdentity {
    pub(crate) fn new(table: String, name: String) -> Self {
        Self { table, name }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct IntrospectedForeignKeyReference {
    pub constraint: IntrospectedConstraintIdentity,
    pub referenced_constraint: IntrospectedConstraintIdentity,
    pub on_delete: FkAction,
    pub on_update: FkAction,
    pub deferrable: Deferrable,
}

impl IntrospectedForeignKey {
    /// Attach MATCH / ON DELETE column subset / validation state read from pg_constraint.
    pub(crate) fn with_options(mut self, options: Option<&ForeignKeyOptions>) -> Self {
        let Some(options) = options else {
            return self;
        };
        match &mut self {
            IntrospectedForeignKey::Single { foreign_key, .. } => {
                foreign_key.options = options.clone();
            }
            IntrospectedForeignKey::Multi { foreign_key, .. } => {
                foreign_key.options = options.clone();
            }
        }
        self
    }
}

/// Constraint metadata that information_schema does not expose, read from
/// pg_constraint so pull and shadow introspection agree.
#[derive(Debug, Default)]
pub(crate) struct ConstraintCatalog {
    /// `(table, constraint)` → `(not_valid, not_enforced)` for CHECK constraints.
    pub check_states: std::collections::HashMap<(String, String), (bool, bool)>,
    /// `(table, constraint)` → foreign-key options.
    pub fk_options: std::collections::HashMap<(String, String), ForeignKeyOptions>,
    /// Table → EXCLUDE constraints, sorted by name.
    pub exclusions: std::collections::HashMap<String, Vec<ExclusionConstraint>>,
    /// Constraint states the model cannot represent.
    pub unsupported: Vec<String>,
}

/// `server_version_num`, so catalog columns added in newer releases are only
/// selected where they exist (confdelsetcols/indnullsnotdistinct: 15, conenforced: 18).
pub(crate) async fn server_version_num(driver: &mut PgDriver) -> Result<i32> {
    let cmd = Qail::get("pg_catalog.pg_settings")
        .columns(["setting"])
        .filter("name", Operator::Eq, "server_version_num");
    let rows = driver
        .fetch_all(&cmd)
        .await
        .map_err(|e| anyhow!("Failed to query server_version_num: {}", e))?;
    parse_required_i32(
        rows.first().and_then(|row| row.get_string(0)),
        "server_version_num",
    )
}

pub(crate) fn constraint_catalog_cmd(public_namespace_oid: String, version_num: i32) -> Qail {
    let mut columns = vec![
        Expr::Named("con.conname".to_string()),
        Expr::Named("src.relname".to_string()),
        Expr::Named("con.contype".to_string()),
        Expr::Named("con.convalidated".to_string()),
        Expr::Named("con.connoinherit".to_string()),
        Expr::Named("con.confmatchtype".to_string()),
