//! Error types for QAIL.

/// Error types for QAIL operations.
#[derive(Debug)]
pub enum QailError {
    /// Failed to parse the QAIL query string.
    Parse {
        /// Byte offset of the error.
        position: usize,
        /// Human-readable error message.
        message: String,
    },

    /// Invalid action (must be get, set, del, or add).
    InvalidAction(String),

    /// Required syntax symbol is missing.
    MissingSymbol {
        /// The missing symbol.
        symbol: &'static str,
        /// Description of the expected symbol.
        description: &'static str,
    },

    /// Invalid operator in expression.
    InvalidOperator(String),

    /// Invalid value in expression.
    InvalidValue(String),

    /// Database-layer error.
    Database(String),

    /// Connection-layer error.
    Connection(String),

    /// Execution-layer error.
    Execution(String),

    /// Validation error.
    Validation(String),

    /// Configuration error.
    Config(String),

    /// I/O error.
    Io(std::io::Error),
}

impl QailError {
    /// Create a parse error at the given position.
    pub fn parse(position: usize, message: impl Into<String>) -> Self {
        Self::Parse {
            position,
            message: message.into(),
        }
    }

    /// Create a missing symbol error.
    pub fn missing(symbol: &'static str, description: &'static str) -> Self {
        Self::MissingSymbol {
            symbol,
            description,
        }
    }
}

impl std::fmt::Display for QailError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse { position, message } => {
                write!(f, "Parse error at position {position}: {message}")
            }
            Self::InvalidAction(action) => {
                write!(
                    f,
                    "Invalid action: '{action}'. Expected: get, set, del, or add"
                )
            }
            Self::MissingSymbol {
                symbol,
                description,
            } => {
                write!(f, "Missing required symbol: {symbol} ({description})")
            }
            Self::InvalidOperator(op) => write!(f, "Invalid operator: '{op}'"),
            Self::InvalidValue(value) => write!(f, "Invalid value: {value}"),
            Self::Database(msg) => write!(f, "Database error: {msg}"),
            Self::Connection(msg) => write!(f, "Connection error: {msg}"),
            Self::Execution(msg) => write!(f, "Execution error: {msg}"),
            Self::Validation(msg) => write!(f, "Validation error: {msg}"),
            Self::Config(msg) => write!(f, "Configuration error: {msg}"),
            Self::Io(err) => write!(f, "IO error: {err}"),
        }
    }
}

impl std::error::Error for QailError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for QailError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Result type alias for QAIL operations.
pub type QailResult<T> = Result<T, QailError>;

/// Error type for query-builder operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QailBuildError {
    /// Applied INSERT scope no longer matches the command to be rendered.
    RlsAppliedInsertScopeInvalid {
        /// Target table carrying applied scope.
        table: String,
        /// Invalidating command change or metadata shape.
        reason: &'static str,
    },
    /// RLS insertion cannot safely stamp the SELECT projection.
    RlsInsertSelectUnsupported {
        /// Target table being scoped.
        table: String,
        /// Scope column that would be stamped.
        column: String,
        /// Unsupported query shape.
        reason: &'static str,
    },
    /// RLS insertion cannot safely align positional values without columns.
    RlsInsertRequiresExplicitColumns {
        /// Target table being scoped.
        table: String,
        /// Tenant column that would be injected.
        tenant_column: String,
    },

    /// RLS-protected INSERT cannot use `OVERRIDING USER VALUE`.
    ///
    /// PostgreSQL discards supplied values for identity columns under it, so
    /// the injected tenant or owner value is not guaranteed to land.
    RlsInsertOverridingUserValueDenied {
        /// Target table being scoped.
        table: String,
        /// Tenant or owner column that would be injected.
        column: String,
    },

    /// RLS-protected updates cannot rewrite the tenant column.
    RlsTenantColumnMutationDenied {
        /// Target table being scoped.
        table: String,
        /// Tenant column that was assigned.
        tenant_column: String,
    },

    /// RLS-protected MERGE query sources need a tenant projection for safe row classification.
    RlsMergeSourceTenantProjectionRequired {
        /// Target table being scoped.
        table: String,
        /// Tenant column that must be projected by the source query.
        tenant_column: String,
    },

    /// `with_rls` was called before the process declared its scope registries.
    ///
    /// Call `qail_core::rls::init_scope_registries(&schema)` (AST injection
    /// from schema metadata) or `declare_policy_only_isolation(reason)` (DB
    /// policies only) at application startup.
    RlsRegistryUninitialized {
        /// Table the query targeted.
        table: String,
    },

    /// A scope registry could not be read (poisoned lock) while scoping.
    ///
    /// Fail-closed: "cannot read the registry" must never be interpreted as
    /// "table is unregistered", or a late poison would disable every
    /// tenant/owner predicate in the process at once.
    RlsRegistryUnavailable {
        /// Table whose registration was being looked up.
        table: String,
        /// Underlying registry error.
        reason: String,
    },

    /// A registered RLS table was scoped with a context lacking the scope it requires.
    ///
    /// Fail-closed: a tenant-registered table needs a tenant (or global)
    /// context; an owner-registered table needs an authenticated user.
    RlsScopeMissing {
        /// Target table being scoped.
        table: String,
        /// The scope that is required (`"tenant"` or `"user"`).
        scope: &'static str,
        /// The column the scope would have been injected on.
        column: String,
    },

    /// A joined RLS relation cannot be scoped through this join kind.
    ///
    /// RIGHT/FULL joins reintroduce rows the ON predicate rejects, so a scope
    /// predicate on the joined side does not isolate.
    RlsJoinKindUnsupported {
        /// Joined relation that required scoping.
        table: String,
        /// The join kind in use.
        join_kind: String,
    },

    /// RLS-protected MERGE INSERT cannot use `OVERRIDING USER VALUE`.
    ///
    /// PostgreSQL discards supplied values for `GENERATED BY DEFAULT` identity
    /// columns under it, so the injected tenant value is not guaranteed to land.
    RlsMergeOverridingUserValueDenied {
        /// Target table being scoped.
        table: String,
        /// Tenant column that would be injected.
        tenant_column: String,
    },

    /// Owner-scoped MERGE is not supported by AST injection.
    RlsOwnerMergeUnsupported {
        /// Target table being scoped.
        table: String,
        /// Owner column registered for the table.
        owner_column: String,
    },

    /// A whole-relation action (TRUNCATE, LOCK TABLE) targets a scoped table.
    ///
    /// Neither statement takes a row predicate, and PostgreSQL row security
    /// does not filter TRUNCATE, so no scope can be applied.
    RlsWholeTableActionDenied {
        /// Target table being scoped.
        table: String,
        /// The whole-relation action.
        action: crate::ast::Action,
    },

    /// Runtime relation registry lock failed.
    RelationRegistryLock(String),

    /// Relation metadata has more than one possible join edge.
    AmbiguousRelation {
        /// Source table.
        from_table: String,
        /// Related table.
        to_table: String,
        /// Number of registered foreign-key candidates.
