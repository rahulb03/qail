//! Tenant Table Registry — tracks which tables require tenant-scope injection.
//!
//! The registry is process-global and **private**: it is populated only
//! through the application-boundary APIs in [`crate::rls`]
//! ([`crate::rls::init_scope_registries`] /
//! [`crate::rls::init_scope_registries_from_tables`]), which seal the
//! isolation mode after verifying something was registered. The only public
//! read is the fallible [`try_lookup_tenant_column`] — a poisoned registry is
//! an error, never "unregistered".
//!
//! # Example
//! ```
//! use qail_core::rls::tenant::try_lookup_tenant_column;
//!
//! qail_core::rls::init_scope_registries_from_tables(&[("orders", "tenant_id")], &[])
//!     .expect("scope registries seal");
//! assert_eq!(try_lookup_tenant_column("orders"), Ok(Some("tenant_id".to_string())));
//! assert_eq!(try_lookup_tenant_column("migrations"), Ok(None));
//! ```

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::RwLock;

/// Registry of tables that participate in tenant-scope isolation.
///
/// Each entry maps a table name to its tenant column (`tenant_id`).
#[derive(Debug, Default)]
pub(crate) struct TenantRegistry {
    tables: HashMap<String, String>,
}

impl TenantRegistry {
    /// Create an empty registry.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Register a table as tenant-scoped.
    pub(crate) fn register(&mut self, table: impl Into<String>, column: impl Into<String>) {
        self.tables.insert(table.into(), column.into());
    }

    /// Lookup the tenant column for a table.
    pub(crate) fn get(&self, table: &str) -> Option<&str> {
        self.tables.get(table).map(|s| s.as_str())
    }

    /// Number of registered tenant tables.
    pub(crate) fn len(&self) -> usize {
        self.tables.len()
    }
}

/// Global tenant registry. Private: the only mutation paths are the
/// crate-internal registration helpers below, and none of them change the
/// process isolation mode — only the boundary APIs in [`crate::rls`] seal
/// it, after verifying something was actually registered.
static TENANT_TABLES: LazyLock<RwLock<TenantRegistry>> =
    LazyLock::new(|| RwLock::new(TenantRegistry::new()));

/// Fallible bulk registration against an explicit lock. A poisoned lock is
/// an error — the boundary must never seal over a registry it could not
/// write. Parameterised on the lock so a test can poison a local one.
pub(crate) fn register_into(
    lock: &RwLock<TenantRegistry>,
    tables: &[(&str, &str)],
) -> Result<usize, String> {
    let mut reg = lock
        .write()
        .map_err(|e| format!("tenant registry lock poisoned: {}", e))?;
    for (table, column) in tables {
        reg.register(*table, *column);
    }
    Ok(tables.len())
}

/// Fallible count against an explicit lock. Never reports a poisoned
/// registry as empty.
pub(crate) fn count_in(lock: &RwLock<TenantRegistry>) -> Result<usize, String> {
    lock.read()
        .map(|r| r.len())
        .map_err(|e| format!("tenant registry lock poisoned: {}", e))
}

/// Fallible lookup against an explicit lock.
pub(crate) fn lookup_in(
    lock: &RwLock<TenantRegistry>,
    table: &str,
) -> Result<Option<String>, String> {
    let registry = lock
        .read()
        .map_err(|e| format!("tenant registry lock poisoned: {}", e))?;
    Ok(registry.get(table).map(|s| s.to_string()))
}

/// Bulk-register into the process registry, propagating a poisoned lock.
pub(crate) fn try_register_tenant_tables(tables: &[(&str, &str)]) -> Result<usize, String> {
    register_into(&TENANT_TABLES, tables)
}

/// Number of tenant-registered tables, or an error if the lock is poisoned.
pub(crate) fn try_tenant_table_count() -> Result<usize, String> {
    count_in(&TENANT_TABLES)
}

/// Register tenant tables from the canonical migrate-parser schema: every
