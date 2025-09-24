//! Type-safe table and column types for compile-time validation.
//!
//! This module provides traits and types that enable compile-time type checking
//! for table/column references and value types.
//!
//! # Example (from generated code)
//! ```ignore
//! use qail_core::prelude::*;
//! use schema::users;
//!
//! Qail::get(users::Users)
//!     .typed_eq(users::age(), 25)  // Compile-time type check
//! ```

use std::marker::PhantomData;

/// Trait for type-safe table references.
///
/// Generated table structs implement this trait.
pub trait Table {
    /// The table name as a static string.
    fn table_name() -> &'static str;

    /// Get table name (instance method for convenience)
    fn name(&self) -> &'static str {
        Self::table_name()
    }
}

// =============================================================================
// Compile-Time Policy Safety (Scenario C)
// =============================================================================

/// Marker trait for data access policies.
pub trait Policy {}

/// Public data, accessible by default.
#[derive(Debug, Clone, Copy)]
pub struct Public;
impl Policy for Public {}

/// Protected data, requires `AdminCap` witness.
#[derive(Debug, Clone, Copy)]
pub struct Protected;
impl Policy for Protected {}

/// Restricted data, requires `SystemCap` witness (highest privilege).
#[derive(Debug, Clone, Copy)]
pub struct Restricted;
impl Policy for Restricted {}

// =============================================================================
// Capability Witnesses (Compile-Time Authorization)
// =============================================================================

/// Marker trait for capability witnesses.
/// A capability witness proves authorization to access protected data.
///
/// **Root of Trust:** Capabilities have private constructors and can only
/// be created via `CapabilityProvider::mint_*()` methods. This ensures
/// that only your authentication layer (middleware, AuthService) can
/// issue capabilities after verifying credentials.
pub trait Capability: 'static + Clone {}

/// No capability - cannot access protected data.
/// This is the only capability that can be freely constructed.
#[derive(Debug, Clone, Copy)]
pub struct NoCap;
impl Capability for NoCap {}

/// Admin capability - can access Protected data.
///
/// **Sealed:** Cannot be constructed directly. Must be obtained from
/// `CapabilityProvider::mint_admin()` in your authentication layer.
///
/// # Example
/// ```ignore
/// // In your auth middleware:
/// impl AuthService {
///     pub fn verify_admin(&self, token: &str) -> Result<AdminCap, AuthError> {
///         let claims = self.verify_jwt(token)?;
///         if claims.role == "admin" {
///             Ok(CapabilityProvider::mint_admin())
///         } else {
///             Err(AuthError::Forbidden)
///         }
///     }
/// }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct AdminCap(()); // Private field = cannot be constructed outside this module
impl Capability for AdminCap {}

/// System capability - can access Restricted data (highest privilege).
///
/// **Sealed:** Cannot be constructed directly. Must be obtained from
/// `CapabilityProvider::mint_system()` in your authentication layer.
#[derive(Debug, Clone, Copy)]
pub struct SystemCap(()); // Private field = cannot be constructed outside this module
impl Capability for SystemCap {}

/// Provider for minting sealed capabilities.
///
/// Only use this in your authentication layer after verifying credentials.
///
/// # Security
/// This is the **Root of Trust** for your data governance system.
/// Place this in a single, auditable location (e.g., auth middleware).
pub struct CapabilityProvider;

impl CapabilityProvider {
    /// Mint an AdminCap after verifying admin privileges.
    ///
    /// **Warning:** Only call this after JWT/session verification confirms admin role.
    #[inline]
    pub fn mint_admin() -> AdminCap {
        AdminCap(())
    }

    /// Mint a SystemCap after verifying system privileges.
    ///
    /// **Warning:** Only call this for internal system operations or superadmin roles.
    #[inline]
    pub fn mint_system() -> SystemCap {
        SystemCap(())
    }
}

/// Trait for compile-time policy enforcement.
///
/// `P: PolicyAllowedBy<C>` means "Policy P can be accessed with Capability C".
pub trait PolicyAllowedBy<C: Capability> {}

// Public is always allowed (by any capability)
impl<C: Capability> PolicyAllowedBy<C> for Public {}

// Protected requires AdminCap or SystemCap
impl PolicyAllowedBy<AdminCap> for Protected {}
impl PolicyAllowedBy<SystemCap> for Protected {}

// Restricted requires SystemCap only
impl PolicyAllowedBy<SystemCap> for Restricted {}

/// A typed column reference with compile-time type AND policy information.
///
/// - `T`: Rust type (e.g., `i32`, `String`)
/// - `P`: Access Policy (default: `Public`)
#[derive(Debug, Clone, Copy)]
pub struct TypedColumn<T, P: Policy = Public> {
    /// Table this column belongs to.
    table: &'static str,
    /// Column name.
    name: &'static str,
    /// PhantomData for type and policy params.
    _phantom: PhantomData<(T, P)>,
}

impl<T, P: Policy> TypedColumn<T, P> {
    /// Create a new typed column.
    pub const fn new(table: &'static str, name: &'static str) -> Self {
        Self {
            table,
            name,
            _phantom: PhantomData,
        }
    }

    /// Get the table name.
    pub const fn table(&self) -> &'static str {
        self.table
    }

    /// Get the column name.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Get qualified name (table.column).
    pub fn qualified(&self) -> String {
        format!("{}.{}", self.table, self.name)
    }

    /// Cast visibility (unsafe, use with caution)
    pub const fn cast_policy<NewP: Policy>(self) -> TypedColumn<T, NewP> {
        TypedColumn {
            table: self.table,
            name: self.name,
            _phantom: PhantomData,
        }
    }

    /// Unlock a protected column with a capability witness.
    ///
    /// This allows accessing protected data by proving authorization:
    /// ```ignore
    /// // Protected column requires AdminCap to unlock
    /// let unlocked = users::password_hash.unlock(&AdminCap);
    /// query.column(unlocked)  // Now compiles!
    /// ```
    ///
    /// Compile-time check ensures capability is sufficient:
    /// - `Public` columns: No unlock needed (but allowed)
    /// - `Protected` columns: Require `AdminCap` or `SystemCap`
    /// - `Restricted` columns: Require `SystemCap`
    pub fn unlock<C: Capability>(self, _witness: &C) -> TypedColumn<T, Public>
    where
        P: PolicyAllowedBy<C>,
    {
        TypedColumn {
            table: self.table,
            name: self.name,
            _phantom: PhantomData,
        }
    }
}

/// Allow TypedColumn to be used where &str is expected.
impl<T, P: Policy> AsRef<str> for TypedColumn<T, P> {
    fn as_ref(&self) -> &str {
        self.name
    }
}

/// Allow TypedColumn to be converted to String.
impl<T, P: Policy> From<TypedColumn<T, P>> for String {
    fn from(col: TypedColumn<T, P>) -> String {
        col.name.to_string()
    }
}

/// Allow &TypedColumn to be converted to String.
impl<T, P: Policy> From<&TypedColumn<T, P>> for String {
    fn from(col: &TypedColumn<T, P>) -> String {
        col.name.to_string()
    }
}

