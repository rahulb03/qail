//! Row-Level Security (RLS) Context for Multi-Tenant SaaS
//!
//! Provides a shared tenant context that all Qail drivers can use
//! for data isolation. Each driver implements isolation differently:
//!
//! - **qail-pg**: `set_config('app.current_tenant_id', ...)` session variables
//! - **qail-qdrant**: metadata filter `{ tenant_id: "..." }` on vector search
//!
//! # Example
//!
//! ```
//! use qail_core::rls::{RlsContext, SuperAdminToken};
//!
//! // Tenant context — scopes data to a single tenant
//! let ctx = RlsContext::tenant("550e8400-e29b-41d4-a716-446655440000");
//! assert_eq!(ctx.tenant_id, "550e8400-e29b-41d4-a716-446655440000");
//!
//! // Super admin — bypasses tenant isolation (requires named constructor)
//! let token = SuperAdminToken::for_system_process("example");
//! let admin = RlsContext::super_admin(token);
//! assert!(admin.bypasses_rls());
//!
//! // Global context — scopes to platform rows (tenant_id IS NULL)
//! let global = RlsContext::global();
//! assert!(global.is_global());
//! ```

/// Scoped LISTEN/NOTIFY channel derivation.
pub mod channel;
/// Owner (user) scope registry.
pub mod owner;
/// Tenant scope registry.
pub mod tenant;

/// Counts of tables registered by [`init_scope_registries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeRegistryCounts {
    /// Tables registered for tenant scope (`tenant_id` column).
    pub tenant: usize,
    /// Tables registered for owner scope (`owner <column>` attribute).
    pub owner: usize,
}

/// How the process declared its AST isolation registries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeRegistryState {
    /// Nothing was declared. `Qail::with_rls` REFUSES to run in this state —
    /// silently scoping nothing was the original false-green.
    Uninitialized,
    /// Registries were populated (from a schema or by explicit registration).
    Initialized,
    /// The application declared that isolation is enforced by DB policies
    /// only; `with_rls` performs no AST injection on any table.
    PolicyOnly,
}

/// A declaration conflicted with the mode this process already sealed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeModeConflict {
    /// The mode already in force.
    pub current: ScopeRegistryState,
    /// The mode that was requested.
    pub requested: ScopeRegistryState,
}

impl std::fmt::Display for ScopeModeConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RLS isolation mode is sealed as {:?}; refusing transition to {:?}",
            self.current, self.requested
        )
    }
}

impl std::error::Error for ScopeModeConflict {}

/// One-way isolation-mode coordinator.
///
/// `Uninitialized` may move to exactly one of `Initialized` or `PolicyOnly`;
/// once sealed, the conflicting transition is refused. The application's
/// security decision is therefore not subject to last-writer-wins from a
/// library, a test, or a late registration.
///
/// The process-wide instance is private to this module: the ONLY ways to
/// reach `Initialized` are [`init_scope_registries`] /
/// [`init_scope_registries_from_tables`] (which populate the registries and
/// refuse to seal if nothing was registered) and
/// [`declare_no_scoped_tables`] (an explicit, reasoned declaration that the
/// schema has none). Crate-internal registration helpers are mode-neutral.
/// Exposing `declare_initialized` on the global would let a caller publish
/// `Initialized` over empty registries — the original silent no-op, one
/// line away. The type is crate-private; tests drive a local instance.
#[derive(Debug)]
pub(crate) struct ScopeModeCoordinator {
    state: std::sync::atomic::AtomicU8,
    policy_only_reason: std::sync::OnceLock<&'static str>,
}

const MODE_UNINITIALIZED: u8 = 0;
const MODE_INITIALIZED: u8 = 1;
const MODE_POLICY_ONLY: u8 = 2;

impl ScopeModeCoordinator {
    /// A fresh, unsealed coordinator.
    pub(crate) const fn new() -> Self {
        Self {
            state: std::sync::atomic::AtomicU8::new(MODE_UNINITIALIZED),
            policy_only_reason: std::sync::OnceLock::new(),
        }
    }

    fn decode(raw: u8) -> ScopeRegistryState {
        match raw {
            MODE_INITIALIZED => ScopeRegistryState::Initialized,
            MODE_POLICY_ONLY => ScopeRegistryState::PolicyOnly,
            _ => ScopeRegistryState::Uninitialized,
        }
    }

    /// Current mode.
    pub(crate) fn state(&self) -> ScopeRegistryState {
        Self::decode(self.state.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Seal as `target`. Idempotent for the same target; refuses the other.
    fn seal(&self, target: u8) -> Result<(), ScopeModeConflict> {
        match self.state.compare_exchange(
            MODE_UNINITIALIZED,
            target,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => Ok(()),
            Err(current) if current == target => Ok(()),
            Err(current) => Err(ScopeModeConflict {
                current: Self::decode(current),
                requested: Self::decode(target),
            }),
        }
    }

    /// Publish `Initialized`. Call AFTER the registries are populated so a
    /// reader never observes `Initialized` with an empty registry.
    ///
    /// Crate-private on purpose: see the type-level docs.
    pub(crate) fn declare_initialized(&self) -> Result<(), ScopeModeConflict> {
        self.seal(MODE_INITIALIZED)
    }

    /// Publish `PolicyOnly` with an auditable reason. The reason is recorded
    /// only when the transition succeeds.
    pub(crate) fn declare_policy_only(
        &self,
        reason: &'static str,
    ) -> Result<(), ScopeModeConflict> {
        self.seal(MODE_POLICY_ONLY)?;
        self.policy_only_reason.get_or_init(|| reason);
        Ok(())
    }

    /// The reason recorded by a successful [`Self::declare_policy_only`].
    pub(crate) fn policy_only_reason(&self) -> Option<&'static str> {
        if self.state() == ScopeRegistryState::PolicyOnly {
            self.policy_only_reason.get().copied()
        } else {
            None
        }
    }
}

impl Default for ScopeModeCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

/// The process-wide isolation mode. Private: reachable only through the
/// boundary APIs below, never declared `Initialized` without a registration.
static SCOPE_MODE: ScopeModeCoordinator = ScopeModeCoordinator::new();

/// Current registry state for this process.
pub fn scope_registry_state() -> ScopeRegistryState {
    SCOPE_MODE.state()
}

/// Why a boundary initialization refused to seal `Initialized`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeInitError {
    /// The process already sealed a conflicting mode.
    ModeConflict(ScopeModeConflict),
    /// Nothing was registered. Sealing `Initialized` over empty registries
    /// would make every `.with_rls()` a silent no-op — the original
    /// false-green. If the schema genuinely has no scoped tables, say so
    /// with [`declare_no_scoped_tables`].
    NoScopedTables,
    /// A registry could not be populated (poisoned lock). The mode is left
    /// untouched so a half-filled registry is never published.
    RegistryUnavailable(String),
}

impl std::fmt::Display for ScopeInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ModeConflict(conflict) => write!(f, "{conflict}"),
            Self::NoScopedTables => write!(
                f,
                "refusing to seal RLS scope registries: no tenant- or owner-scoped tables were registered (declare_no_scoped_tables(reason) if that is intentional)"
            ),
            Self::RegistryUnavailable(why) => {
                write!(f, "RLS scope registry unavailable: {why}")
            }
        }
    }
}

impl std::error::Error for ScopeInitError {}

impl From<ScopeModeConflict> for ScopeInitError {
    fn from(conflict: ScopeModeConflict) -> Self {
        Self::ModeConflict(conflict)
    }
}

/// Seal `Initialized` only if the registries hold at least one table.
///
