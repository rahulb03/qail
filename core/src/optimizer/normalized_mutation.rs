use crate::ast::{
    Action, Cage, CageKind, Condition, Expr, LogicalOp, OnConflict, OverridingKind, Qail, Value,
};
use std::collections::HashSet;

/// Canonical condition clause used by mutation normalization.
#[derive(Debug, Clone, PartialEq)]
pub struct MutationClause {
    pub logical_op: LogicalOp,
    pub conditions: Vec<Condition>,
}

/// Canonical representation for the rewrite-safe subset of mutation queries.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedMutation {
    pub action: Action,
    pub table: String,
    pub columns: Vec<Expr>,
    pub payload: Vec<MutationClause>,
    pub filters: Vec<MutationClause>,
    pub returning: Option<Vec<Expr>>,
    pub on_conflict: Option<OnConflict>,
    pub source_query: Option<Box<Qail>>,
    pub default_values: bool,
    pub overriding: Option<OverridingKind>,
    pub from_tables: Vec<String>,
    pub using_tables: Vec<String>,
    pub only_table: bool,
}

/// Errors returned when a query cannot be normalized into the supported mutation subset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizeMutationError {
    UnsupportedAction(Action),
    UnsupportedFeature(&'static str),
    InvalidShape(&'static str),
}

impl std::fmt::Display for NormalizeMutationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedAction(action) => {
                write!(
                    f,
                    "mutation normalization only supports ADD/SET/DEL, got {}",
                    action
                )
            }
            Self::UnsupportedFeature(feature) => {
                write!(f, "unsupported mutation feature: {}", feature)
            }
            Self::InvalidShape(shape) => write!(f, "invalid mutation shape: {}", shape),
        }
    }
}

impl std::error::Error for NormalizeMutationError {}

/// Normalize a QAIL mutation (`ADD`, `SET`, `DEL`) into a canonical representation.
pub fn normalize_mutation(qail: &Qail) -> Result<NormalizedMutation, NormalizeMutationError> {
    NormalizedMutation::try_from(qail)
}

impl TryFrom<&Qail> for NormalizedMutation {
    type Error = NormalizeMutationError;

    fn try_from(qail: &Qail) -> Result<Self, Self::Error> {
        if !matches!(qail.action, Action::Add | Action::Set | Action::Del) {
            return Err(NormalizeMutationError::UnsupportedAction(qail.action));
        }

        reject_unsupported_mutation_features(qail)?;

        let mut payload = Vec::new();
        let mut filters = Vec::new();
        for cage in &qail.cages {
            match &cage.kind {
                CageKind::Payload => payload.push(MutationClause {
                    logical_op: cage.logical_op,
                    conditions: cage.conditions.clone(),
                }),
                CageKind::Filter => filters.push(MutationClause {
                    logical_op: cage.logical_op,
                    conditions: cage.conditions.clone(),
                }),
                CageKind::Sort(_) => {
                    return Err(NormalizeMutationError::UnsupportedFeature("ORDER BY cages"));
                }
                CageKind::Limit(_) => {
                    return Err(NormalizeMutationError::UnsupportedFeature("LIMIT cages"));
                }
                CageKind::Offset(_) => {
                    return Err(NormalizeMutationError::UnsupportedFeature("OFFSET cages"));
                }
                CageKind::Sample(_) => {
                    return Err(NormalizeMutationError::UnsupportedFeature("sample cages"));
                }
                CageKind::Qualify => {
                    return Err(NormalizeMutationError::UnsupportedFeature("QUALIFY cages"));
                }
                CageKind::Partition => {
                    return Err(NormalizeMutationError::UnsupportedFeature("GROUP BY cages"));
                }
            }
        }

        match qail.action {
            Action::Add => {
                if !qail.from_tables.is_empty() || !qail.using_tables.is_empty() || qail.only_table
                {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "INSERT with FROM/USING/ONLY",
                    ));
                }
