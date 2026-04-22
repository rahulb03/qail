//! Catalog facts that `information_schema` flattens or omits.
//!
//! Shared by `qail pull` (`introspection.rs`) and live-schema introspection
//! (`shadow.rs`: drift checks and post-apply verify), so both read the same
//! type identity, generation kind, collation, and sequence settings.

use anyhow::{Result, anyhow};
use qail_core::ast::{
    Condition, Expr, FunctionOptions, IdentityOptions, JoinKind, Operator, Qail, Value,
};
use qail_core::migrate::ColumnType;
use qail_pg::driver::PgDriver;
use std::collections::{BTreeMap, HashMap, HashSet};

// pg_depend.classid values (OIDs of the catalogs themselves; fixed by initdb).
const PG_CLASS_RELID: &str = "1259";
const PG_TYPE_RELID: &str = "1247";
const PG_PROC_RELID: &str = "1255";

fn join_eq(left: &str, right: &str) -> Condition {
    Condition {
        left: Expr::Named(left.to_string()),
        op: Operator::Eq,
        value: Value::Column(right.to_string()),
        is_array_unnest: false,
    }
}

fn named(column: &str) -> Expr {
    Expr::Named(column.to_string())
}

fn catalog_call(name: &str, args: &[&str]) -> Expr {
    Expr::FunctionCall {
        name: format!("pg_catalog.{name}"),
        args: args.iter().map(|arg| named(arg)).collect(),
        alias: None,
    }
}

fn text_list(values: &[&str]) -> Value {
    Value::Array(
        values
            .iter()
            .map(|value| Value::String((*value).to_string()))
            .collect(),
    )
}

fn is_system_schema(name: &str) -> bool {
    name == "information_schema" || name.starts_with("pg_")
}

/// Parse PostgreSQL text-array output (`{a,"b c",d}`).
pub(crate) fn parse_text_array(raw: &str) -> Vec<String> {
    let Some(inner) = raw
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
    else {
        return Vec::new();
    };
    if inner.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if in_quotes => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => out.push(std::mem::take(&mut current)),
            _ => current.push(ch),
        }
    }
    out.push(current);
    out
}

/// Extension-member object OIDs per catalog (pg_depend deptype 'e').
async fn extension_members(driver: &mut PgDriver) -> Result<HashMap<String, HashSet<String>>> {
    let cmd = Qail::get("pg_catalog.pg_depend")
        .columns(["classid", "objid"])
        .filter("deptype", Operator::Eq, "e");
    let rows = driver
        .fetch_all(&cmd)
        .await
        .map_err(|e| anyhow!("Failed to query extension members: {}", e))?;
    let mut members: HashMap<String, HashSet<String>> = HashMap::new();
    for row in rows {
        members.entry(row.text(0)).or_default().insert(row.text(1));
    }
    Ok(members)
}

// ── Columns ─────────────────────────────────────────────────────────────

/// Per-column catalog facts.
#[derive(Debug, Clone, Default)]
pub(crate) struct ColumnCatalog {
    /// `format_type(atttypid, atttypmod)` — exact declared type.
    pub formatted_type: String,
    /// `pg_attribute.attgenerated`: empty, `s` (stored) or `v` (virtual).
    pub attgenerated: String,
    /// Column collation when it differs from the type's default collation.
    pub collation: Option<String>,
    /// The collation is not a built-in (`pg_catalog`) collation.
    pub custom_collation: bool,
    /// `schema.type` when the column type (or array element type) lives in a
    /// non-system schema other than the pulled one and is not extension-owned.
    pub foreign_type: Option<String>,
}

