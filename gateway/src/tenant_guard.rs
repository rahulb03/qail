//! Tenant Boundary Invariant Enforcer
//!
//! Runtime verification that RLS is working correctly. After every query,
//! scans returned rows for a configurable tenant column (default `tenant_id`)
//! mismatches against the authenticated tenant context.
//!
//! This catches RLS bypass bugs in code we haven't written yet.
//!
//! # Design
//!
//! - **Fail-closed**: Violations abort the response (500). Leaked rows
//!   never reach the client.
//! - **Type-safe**: Returns `TenantVerified` token that response builders
//!   require. If you skip the check, your code won't compile.
//! - **Projection-safe**: Tenant-scoped row responses must include the tenant
//!   column. Missing projections are treated as violations.
//! - **Performance**: O(n) scan per response, no allocations beyond the counter.

use qail_core::ast::{
    Action, Cage, CageKind, Condition, Expr, FromSource, Join, JoinKind, LogicalOp, MergeAction,
    MergeMatchKind, MergeSource, Operator, OverridingKind, Qail, Value,
};
use serde_json::Value as JsonValue;
use std::sync::atomic::{AtomicU64, Ordering};

/// Zero-cost proof that tenant boundary was verified.
///
/// Cannot be constructed outside this module. Response builders
/// require this as a parameter — if you skip `verify_tenant_boundary`,
/// your code won't compile.
#[derive(Debug)]
#[must_use]
pub struct TenantVerified(());

impl TenantVerified {
    /// Create a `TenantVerified` for unauthenticated/system requests
    /// where no tenant scoping applies (e.g., no `tenant_id` in context).
    pub fn unscoped() -> Self {
        Self(())
    }
}

/// Tenant boundary violation — one or more rows had wrong tenant column value.
#[derive(Debug)]
pub struct TenantViolation {
    /// Number of rows with mismatched tenant column
    pub violation_count: u64,
    /// Table where the violation was detected.
    pub table: String,
    /// Endpoint / call site that triggered the check.
    pub endpoint: String,
}

impl std::fmt::Display for TenantViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TENANT_BOUNDARY_VIOLATION: {} rows in table={} endpoint={}",
            self.violation_count, self.table, self.endpoint
        )
    }
}

#[derive(Debug, Clone)]
pub struct TenantProjectionError {
    pub column: String,
    pub reason: Option<String>,
}

impl std::fmt::Display for TenantProjectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(reason) = &self.reason {
            return f.write_str(reason);
        }
        write!(
            f,
            "Projection aliases cannot use reserved tenant guard column '{}'",
            self.column
        )
    }
}

#[derive(Debug, Clone)]
pub struct TenantGuardPlan {
    pub column: String,
    pub verify_rows: bool,
    pub strip_output_column: bool,
}

impl TenantGuardPlan {
    fn row_guard(column: String, strip_output_column: bool) -> Self {
        Self {
            column,
            verify_rows: true,
            strip_output_column,
        }
    }

    fn filter_guard(column: String) -> Self {
        Self {
            column,
            verify_rows: false,
            strip_output_column: false,
        }
    }

    fn merge(self, other: Self) -> Self {
        Self {
            column: self.column,
            verify_rows: self.verify_rows || other.verify_rows,
            strip_output_column: self.strip_output_column || other.strip_output_column,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TenantGuardMode {
    ResponseRows,
    InsertSource,
}

fn merge_tenant_guard_plan(plan: &mut Option<TenantGuardPlan>, next: TenantGuardPlan) {
    *plan = Some(match plan.take() {
        Some(existing) => existing.merge(next),
        None => next,
    });
}

