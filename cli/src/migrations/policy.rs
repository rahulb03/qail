//! Migration policy loading from qail.toml.
//!
//! The policy is resolved by walking from the current directory to the
//! filesystem root, taking the nearest `qail.toml` that declares
//! `[migrations.policy]`. This mirrors `nearest_qail_toml` in the LSP and the
//! config lookup in `schema_tools`, so the answer no longer depends on which
//! directory `qail` happened to be invoked from.
//!
//! Two rules keep the resolution honest:
//!
//! - Every run prints which file the policy came from. A policy that silently
//!   fails to load is indistinguishable from one that loaded and permitted the
//!   operation, and that is the failure this module exists to prevent.
//! - When no file declares a policy, destructive operations are refused rather
//!   than falling back to the permissive default. `require-flag` is a fine
//!   default for a project that never drops anything; it is not a safe silent
//!   answer to "may I drop this column?".

use crate::colors::*;
use anyhow::{Context, Result, anyhow, bail};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnforcementMode {
    Deny,
    #[default]
    RequireFlag,
    Allow,
}

impl EnforcementMode {
    fn parse(raw: &str, field: &str, source: &Path) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "deny" => Ok(Self::Deny),
            "require-flag" | "require_flag" | "requireflag" => Ok(Self::RequireFlag),
            "allow" => Ok(Self::Allow),
            other => bail!(
                "Invalid migrations.policy.{} value '{}' in {}. Allowed: deny, require-flag, allow",
                field,
                other,
                source.display()
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::RequireFlag => "require-flag",
            Self::Allow => "allow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReceiptValidationMode {
    Warn,
    #[default]
    Error,
}

impl ReceiptValidationMode {
    fn parse(raw: &str, source: &Path) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "warn" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            other => bail!(
                "Invalid migrations.policy.receipt_validation value '{}' in {}. Allowed: warn, error",
                other,
                source.display()
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MigrationPolicy {
    pub destructive: EnforcementMode,
    pub lock_risk: EnforcementMode,
    pub lock_risk_max_score: u8,
    pub require_shadow_receipt: bool,
    pub allow_no_shadow_receipt: bool,
    pub receipt_validation: ReceiptValidationMode,
    /// The `qail.toml` this policy came from.
    ///
    /// When `declared` is false this is the nearest `qail.toml` found (which
    /// declared no policy), or `None` when no file was found at all.
    pub source: Option<PathBuf>,
    /// Whether a `[migrations.policy]` table was actually declared.
    ///
    /// When false, every field above is a default that nobody chose, and
    /// destructive operations are refused — see
    /// [`ensure_destructive_policy_declared`].
    pub declared: bool,
}

impl Default for MigrationPolicy {
    fn default() -> Self {
        Self {
            destructive: EnforcementMode::RequireFlag,
            lock_risk: EnforcementMode::RequireFlag,
            lock_risk_max_score: 90,
            require_shadow_receipt: true,
            allow_no_shadow_receipt: true,
            receipt_validation: ReceiptValidationMode::Error,
            source: None,
