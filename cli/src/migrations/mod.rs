//! Migration operations for QAIL CLI
//!
//! Modular migration system with classification support.
//!
//! Submodules:
//! - `types`: MigrationClass enum and helpers
//! - `status`: Migration status and history
//! - `up`: Apply migrations forward
//! - `down`: Rollback migrations
//! - `plan`: Preview SQL without executing
//! - `analyze`: Impact analysis on codebase
//! - `watch`: Live schema monitoring
//! - `create`: Create new migration files

mod analyze;
mod apply;
mod create;
mod down;
mod failpoint;
mod lock;
mod plan;
mod policy;
mod receipt;
mod reset;
mod risk;
mod rollback;
mod status;
pub mod types;
mod up;
mod verify;
#[cfg(feature = "watch")]
mod watch;

pub use analyze::migrate_analyze;
pub use apply::{ApplyPhase, MigrateApplyOptions, MigrateDirection, migrate_apply};
pub use create::migrate_create;
pub use down::migrate_down;
pub use failpoint::maybe_failpoint;
pub use lock::acquire_migration_lock;
pub use plan::migrate_plan;
pub use policy::{
    EnforcementMode, MigrationPolicy, PolicyResolution, ReceiptValidationMode,
    ensure_destructive_policy_declared, load_migration_policy, resolve_migration_policy,
};
pub use receipt::{
    MigrationReceipt, ReceiptSignatureStatus, StoredMigrationReceipt,
    ensure_migration_receipt_columns, now_epoch_ms, runtime_actor, runtime_git_sha,
    verify_stored_receipt_signature, write_migration_receipt,
};
pub use reset::migrate_reset;
pub use rollback::migrate_rollback;
pub use status::migrate_status;
pub use up::{MigrateUpOptions, migrate_up};
#[cfg(feature = "watch")]
pub use watch::watch_schema;

use anyhow::Context;
use qail_core::ast::{Action, Constraint, Expr, Qail};
use qail_core::parser::schema::Schema;
use qail_core::transpiler::ToSql;
use qail_pg::PgDriver;
use std::path::{Path, PathBuf};

/// Resolve the deltas directory for migration files.
///
/// Resolution order, walking from the current directory to the filesystem root:
/// 1. `migrations_dir` from the nearest `qail.toml` `[project]` that declares it
/// 2. `deltas/` beside the nearest `qail.toml`, or in the current directory when
///    there is no config at all
///
/// A declared `migrations_dir` is resolved against the directory of the file
/// that declared it, so `migrations_dir = "../db/deltas"` names the same
/// directory no matter where `qail` was invoked from.
pub fn resolve_deltas_dir(create_if_missing: bool) -> anyhow::Result<PathBuf> {
    let cwd = crate::project::current_dir()?;
    resolve_deltas_dir_from(&cwd, create_if_missing)
}

/// [`resolve_deltas_dir`], starting the walk at `start` instead of the current
/// directory.
pub fn resolve_deltas_dir_from(start: &Path, create_if_missing: bool) -> anyhow::Result<PathBuf> {
    let configs = crate::project::ancestor_configs(start);

    // 1. The nearest qail.toml that declares [project].migrations_dir wins. A
    //    nearer file that declares none does not mask an ancestor that does.
    for config_path in &configs {
        let Some(declared) = declared_migrations_dir(config_path)? else {
            continue;
        };
        let path = crate::project::config_root(config_path).join(&declared);

        if path.is_dir() {
            return Ok(path);
        }
        if create_if_missing {
            std::fs::create_dir_all(&path)
                .with_context(|| format!("Failed to create migrations_dir '{}'", path.display()))?;
            return Ok(path);
        }
        // Declared but absent. Falling back to `deltas/` here would run a
        // different set of migrations than the config asked for.
        anyhow::bail!(
            "migrations_dir '{}' declared in {} resolves to '{}', which does not exist.\n\
             Create that directory, correct the path, or run 'qail init'.",
            declared,
            config_path.display(),
            path.display()
        );
    }
