//! Named Migration Format
//!
//! Provides metadata parsing for migration files with headers:
//! ```sql
//! -- migration: 003_add_user_avatar
//! -- depends: 002_add_users
//! -- author: orion
//! ```

use std::collections::HashSet;

/// Metadata for a named migration.
#[derive(Debug, Clone, Default)]
pub struct MigrationMeta {
    /// Migration name (e.g., "003_add_user_avatar")
    pub name: String,
    /// Dependencies - migrations that must run before this one
    pub depends: Vec<String>,
    /// Author of the migration
    pub author: Option<String>,
    /// Creation timestamp
    pub created: Option<String>,
}

impl MigrationMeta {
    /// Create a new migration metadata with just a name.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ..Default::default()
        }
    }

    /// Set migration dependencies.
    pub fn with_depends(mut self, deps: Vec<String>) -> Self {
        self.depends = deps;
        self
    }

    /// Set migration author.
    pub fn with_author(mut self, author: &str) -> Self {
        self.author = Some(author.to_string());
        self
    }

    /// Generate metadata header for a migration file.
    pub fn to_header(&self) -> String {
        let mut lines = vec![format!("-- migration: {}", self.name)];

        if !self.depends.is_empty() {
            lines.push(format!("-- depends: {}", self.depends.join(", ")));
        }

        if let Some(ref author) = self.author {
            lines.push(format!("-- author: {}", author));
        }

        if let Some(ref created) = self.created {
            lines.push(format!("-- created: {}", created));
        }

        lines.push(String::new()); // blank line after header
        lines.join("\n")
    }
}

/// Parse migration metadata from file content.
/// Looks for lines starting with `-- migration:`, `-- depends:`, `-- author:`, `-- created:`.
pub fn parse_migration_meta(content: &str) -> Option<MigrationMeta> {
    let mut meta = MigrationMeta::default();
    let mut found_name = false;

    for line in content.lines() {
        let line = line.trim();

        if let Some(name) = line.strip_prefix("-- migration:") {
            meta.name = name.trim().to_string();
            found_name = true;
        } else if let Some(deps) = line.strip_prefix("-- depends:") {
            meta.depends = deps
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        } else if let Some(author) = line.strip_prefix("-- author:") {
            meta.author = Some(author.trim().to_string());
        } else if let Some(created) = line.strip_prefix("-- created:") {
            meta.created = Some(created.trim().to_string());
        } else if !line.starts_with("--") && !line.is_empty() {
            // Stop parsing once we hit non-comment content
            break;
        }
    }

    if found_name { Some(meta) } else { None }
}

/// Validate migration dependencies (check for cycles and missing deps).
pub fn validate_dependencies(migrations: &[MigrationMeta]) -> Result<Vec<String>, String> {
    let mut names = HashSet::new();
    for mig in migrations {
        if mig.name.trim().is_empty() {
            return Err("Migration name must not be empty".to_string());
        }
        if !names.insert(mig.name.as_str()) {
            return Err(format!("Duplicate migration name '{}'", mig.name));
        }
    }

    for mig in migrations {
        for dep in &mig.depends {
            if !names.contains(dep.as_str()) {
                return Err(format!(
