//! # SPARK-Level Compile-Time Safety in Qail
//!
//! This example demonstrates how Qail achieves the same level of correctness
//! guarantees as Ada/SPARK — but for database queries instead of avionics.
//!
//! Every proof listed here is enforced BY THE COMPILER, not at runtime.
//! If this file compiles, ALL safety invariants are satisfied.
//!
//! ## Proof Categories:
//! 1. **Column Existence** — TypedColumn<T> with ColumnValue<C>
//! 2. **Type-Safe Filters** — typed_eq() rejects type mismatches
//! 3. **Relationship Graph** — RelatedTo<T> prevents invalid joins
//! 4. **Data Governance** — CapQuery<C> + PolicyAllowedBy<C>
//! 5. **Tenant Isolation** — RequiresRls + RlsQuery<T> proof witness
//!
//! Run:  cargo run --example spark_safety_demo -p qail-core
//!
//! ## What Makes This SPARK-Level?
//!
//! In SPARK/Ada, you write contracts (pre/post conditions) and the prover
//! verifies them at compile time. In Qail, the RUST TYPE SYSTEM is the prover:
//!
//!   SPARK:  `Pre => (X > 0)` — prover rejects negative X
//!   Qail:   `T: DirectBuild` — compiler rejects unproven RLS queries
//!
//! No proc macros. No external tools. No database connection at compile time.
//! The compiler IS the theorem prover.

use qail_core::ast::{Operator, Qail, SortOrder, Value};
use qail_core::rls::RlsContext;
use qail_core::transpiler::ToSql;
use qail_core::typed::*;

// ============================================================================
// SCHEMA DEFINITION (simulates `qail types schema.qail` codegen output)
// ============================================================================
//
// In production, `qail types` generates this from your schema.qail files.
// Here we define it manually to show exactly what the compiler sees.
//
// Schema:
//   users         — platform table (no operator_id) → DirectBuild
//   operators     — platform table (no operator_id) → DirectBuild
//   orders        — tenant table (has operator_id)  → RequiresRls
//   bookings      — tenant table (has operator_id)  → RequiresRls
//   audit_logs    — system table (restricted access) → DirectBuild + Restricted columns

// ──────────────────────────────────────────────────────────────────────────────
// Table: users (platform-level, no RLS)
// ──────────────────────────────────────────────────────────────────────────────
pub struct Users;
impl Table for Users {
    fn table_name() -> &'static str {
        "users"
    }
}
impl AsRef<str> for Users {
    fn as_ref(&self) -> &str {
        "users"
    }
}
impl From<Users> for String {
    fn from(_: Users) -> String {
        "users".into()
    }
}
impl DirectBuild for Users {} // ← No operator_id, no RLS needed

#[allow(non_upper_case_globals)]
pub mod users {
    use super::*;
    pub const id: TypedColumn<uuid::Uuid> = TypedColumn::new("users", "id");
    pub const email: TypedColumn<String> = TypedColumn::new("users", "email");
    pub const role: TypedColumn<String> = TypedColumn::new("users", "role");
    pub const password_hash: TypedColumn<String, Protected> =
        TypedColumn::new("users", "password_hash");
    pub const created_at: TypedColumn<chrono::DateTime<chrono::Utc>> =
        TypedColumn::new("users", "created_at");
}

// ──────────────────────────────────────────────────────────────────────────────
// Table: operators (platform-level, no RLS)
// ──────────────────────────────────────────────────────────────────────────────
pub struct Operators;
impl Table for Operators {
    fn table_name() -> &'static str {
        "operators"
    }
}
impl AsRef<str> for Operators {
    fn as_ref(&self) -> &str {
        "operators"
