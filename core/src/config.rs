//! Centralized configuration for the Qail ecosystem.
//!
//! Reads `qail.toml` with env-expansion (`${VAR}`, `${VAR:-default}`)
//! and layered priority: Env > TOML > Defaults.
//!
//! # Example
//! ```ignore
//! let config = QailConfig::load()?;
//! let pg_url = config.postgres_url();
//! ```

use std::path::Path;

/// Error type for configuration loading.
#[derive(Debug)]
pub enum ConfigError {
    /// Config file not found.
    NotFound(String),

    /// I/O error reading config.
    Read(std::io::Error),

    /// TOML parse error.
    Parse(toml::de::Error),

    /// Invalid config structure or type.
    Invalid(String),

    /// Required env var not set.
    MissingEnvVar(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "Config file not found: {path}"),
            Self::Read(err) => write!(f, "Failed to read config: {err}"),
            Self::Parse(err) => write!(f, "Failed to parse TOML: {err}"),
            Self::Invalid(msg) => write!(f, "Invalid qail.toml: {msg}"),
            Self::MissingEnvVar(var) => {
                write!(f, "Missing required environment variable: {var}")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(err) => Some(err),
            Self::Parse(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ConfigError {
    fn from(value: std::io::Error) -> Self {
        Self::Read(value)
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(value: toml::de::Error) -> Self {
        Self::Parse(value)
    }
}

/// Result alias for config operations.
pub type ConfigResult<T> = Result<T, ConfigError>;

// ────────────────────────────────────────────────────────────
// Top-level config
// ────────────────────────────────────────────────────────────

/// Root config — deserialized from `qail.toml`.
///
/// All sections are optional for backward compatibility.
#[derive(Debug, Clone, Default)]
pub struct QailConfig {
    /// `[project]` section.
    pub project: ProjectConfig,

    /// `[postgres]` section.
    pub postgres: PostgresConfig,

    /// `[qdrant]` section (optional).
    pub qdrant: Option<QdrantConfig>,

    /// `[gateway]` section (optional).
    pub gateway: Option<GatewayConfig>,

    /// `[access]` section (optional native vertical access policy).
    pub access: Option<AccessPolicyConfig>,

    /// `[[sync]]` rules.
    pub sync: Vec<SyncRule>,
}

// ────────────────────────────────────────────────────────────
// Section structs
// ────────────────────────────────────────────────────────────

/// `[project]` — project metadata.
#[derive(Debug, Clone)]
pub struct ProjectConfig {
    /// Project name.
    pub name: String,

    /// Database mode (`postgres`, `hybrid`).
    pub mode: String,

    /// Default `.qail` schema file path.
    pub schema: Option<String>,
