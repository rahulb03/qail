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

                if !filters.is_empty() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "INSERT filter cages",
                    ));
                }

                let inserts_from_non_payload =
                    qail.default_values || qail.source_query.is_some() || qail.columns.is_empty();

                if inserts_from_non_payload {
                    if !payload.is_empty() {
                        return Err(NormalizeMutationError::InvalidShape(
                            "payload cages with DEFAULT VALUES or INSERT ... SELECT",
                        ));
                    }
                } else if payload.len() != 1 {
                    return Err(NormalizeMutationError::InvalidShape(
                        "INSERT requires exactly one payload cage",
                    ));
                }
            }
            Action::Set => {
                if !qail.using_tables.is_empty() {
                    return Err(NormalizeMutationError::UnsupportedFeature("UPDATE USING"));
                }
                if qail.on_conflict.is_some() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "UPDATE ON CONFLICT",
                    ));
                }
                if qail.source_query.is_some() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "UPDATE source query",
                    ));
                }
                if qail.default_values {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "UPDATE DEFAULT VALUES",
                    ));
                }
                if qail.overriding.is_some() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "UPDATE OVERRIDING",
                    ));
                }
            }
            Action::Del => {
                if !qail.from_tables.is_empty() {
                    return Err(NormalizeMutationError::UnsupportedFeature("DELETE FROM"));
                }
                if !payload.is_empty() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "DELETE payload cages",
                    ));
                }
                if qail.on_conflict.is_some() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "DELETE ON CONFLICT",
                    ));
                }
                if qail.source_query.is_some() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "DELETE source query",
                    ));
                }
                if qail.default_values {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "DELETE DEFAULT VALUES",
                    ));
                }
                if qail.overriding.is_some() {
                    return Err(NormalizeMutationError::UnsupportedFeature(
                        "DELETE OVERRIDING",
                    ));
                }
            }
            _ => return Err(NormalizeMutationError::UnsupportedAction(qail.action)),
        }

        Ok(Self {
            action: qail.action,
            table: qail.table.clone(),
            columns: qail.columns.clone(),
            payload,
            filters,
            returning: qail.returning.clone(),
            on_conflict: qail.on_conflict.clone(),
            source_query: qail.source_query.clone(),
            default_values: qail.default_values,
            overriding: qail.overriding,
            from_tables: qail.from_tables.clone(),
            using_tables: qail.using_tables.clone(),
            only_table: qail.only_table,
        })
    }
}

impl NormalizedMutation {
    /// Apply deterministic cleanup on supported mutation shapes.
    ///
    /// Cleanup rules:
    /// - merge multiple `SET` payload cages into one (preserving assignment order)
    /// - merge all `AND` filter clauses into one clause
    /// - merge all `OR` filter clauses into one clause
    /// - remove empty filter clauses
    /// - sort and dedupe filter conditions
    pub fn cleaned(&self) -> Self {
        let mut cleaned = self.clone();

        if cleaned.action == Action::Set {
            let mut merged_payload = Vec::new();
            for clause in &cleaned.payload {
                merged_payload.extend(clause.conditions.clone());
            }
