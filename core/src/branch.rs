//! Branch Context for Data Virtualization
//!
//! Provides branch identity for row-level branching ("GitHub for Databases").
//! Each request can target a specific branch via the `X-Branch-ID` header.
//!
//! When on main (no branch), queries hit tables directly.
//! When on a branch, reads merge main + overlay, writes go to overlay.
//!
//! # Example
//!
//! ```
//! use qail_core::branch::BranchContext;
//!
//! // Main branch — no overlay
//! let ctx = BranchContext::main();
//! assert!(ctx.is_main());
//!
//! // Feature branch — reads merge, writes go to overlay
//! let ctx = BranchContext::branch("feature-auth");
//! assert_eq!(ctx.branch_name(), Some("feature-auth"));
//! ```

/// Branch context for data virtualization.
///
/// Determines which branch a request targets. When a branch is active,
/// the gateway applies Copy-on-Write semantics:
/// - **Reads**: main rows UNION branch overlay (overlay wins on PK conflict)
/// - **Writes**: inserted/updated rows go to `_qail_branch_rows` overlay
/// - **Deletes**: a tombstone marker is added to the overlay
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchContext {
    /// Branch name (None = main/default branch)
    branch_id: Option<String>,
}

impl BranchContext {
    /// Maximum branch name length.
    pub const MAX_NAME_LEN: usize = 64;

    /// Create a context targeting the main branch (no overlay).
    pub fn main() -> Self {
        Self { branch_id: None }
    }

    /// Create a context targeting a named branch.
    ///
    /// # Panics
    /// Panics if the branch name is invalid. Use `try_branch` for fallible creation.
    pub fn branch(name: &str) -> Self {
        assert!(
            Self::is_valid_name(name),
            "Invalid branch name: '{}'. Must be 1-{} chars, alphanumeric/hyphen/underscore/dot only.",
            name,
            Self::MAX_NAME_LEN
        );
        Self {
            branch_id: Some(name.to_string()),
        }
    }

    /// Try to create a branch context, returning None if the name is invalid.
    pub fn try_branch(name: &str) -> Option<Self> {
        if Self::is_valid_name(name) {
            Some(Self {
                branch_id: Some(name.to_string()),
            })
        } else {
            None
        }
    }

    /// Parse an optional branch header value into a [`BranchContext`].
    ///
    /// Rules:
    /// - `None`, empty string, and `main` (case-insensitive) map to main.
    /// - Any other value must pass [`Self::is_valid_name`].
    pub fn parse_header(value: Option<&str>) -> Result<Self, String> {
        match value {
            None => Ok(Self::main()),
            Some(name) if name.is_empty() || name.eq_ignore_ascii_case("main") => Ok(Self::main()),
            Some(name) if Self::is_valid_name(name) => Ok(Self {
                branch_id: Some(name.to_string()),
            }),
            Some(name) => Err(format!(
                "Invalid branch name '{}'. Use 1-{} ASCII alphanumeric/._- characters",
                name,
                Self::MAX_NAME_LEN
            )),
        }
    }

    /// Create from an optional branch name (None = main).
    pub fn from_header(value: Option<&str>) -> Result<Self, String> {
        Self::parse_header(value)
    }

    /// Validate a branch name.
    ///
    /// Rules:
    /// - 1 to 64 characters
    /// - Only alphanumeric, hyphens (`-`), underscores (`_`), and dots (`.`)
    /// - Must not start with `.` or `-`
    pub fn is_valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= Self::MAX_NAME_LEN
            && !name.starts_with('.')
            && !name.starts_with('-')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    }

    /// Returns true if this is the main branch.
    pub fn is_main(&self) -> bool {
        self.branch_id.is_none()
    }

    /// Returns true if this is a named branch (not main).
    pub fn has_branch(&self) -> bool {
        self.branch_id.is_some()
    }
