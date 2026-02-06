use crate::ast::{
    Action, Cage, CageKind, Condition, Expr, Join, JoinKind, LogicalOp, Qail, SortOrder, Value,
};
use std::collections::HashSet;

/// Canonical representation for the rewrite-safe subset of `SELECT`.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedSelect {
    pub table: String,
    pub columns: Vec<Expr>,
    pub joins: Vec<NormalizedJoin>,
    pub filters: Vec<FilterClause>,
    pub order_by: Vec<OrderByItem>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// Canonical JOIN item.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedJoin {
    pub table: String,
    pub kind: JoinKind,
    pub on: Option<Vec<Condition>>,
    pub on_true: bool,
}

/// Canonical WHERE clause block.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterClause {
    pub logical_op: LogicalOp,
    pub conditions: Vec<Condition>,
}

/// Canonical ORDER BY item.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderByItem {
    pub expr: Expr,
    pub order: SortOrder,
}

/// Errors returned when a query cannot be normalized into the supported subset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizeError {
    UnsupportedAction(Action),
    UnsupportedFeature(&'static str),
    DuplicateClause(&'static str),
}

impl std::fmt::Display for NormalizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedAction(action) => {
                write!(f, "normalization only supports SELECT, got {}", action)
            }
            Self::UnsupportedFeature(feature) => {
                write!(f, "unsupported SELECT feature: {}", feature)
            }
            Self::DuplicateClause(clause) => {
                write!(f, "duplicate {} clause is not supported", clause)
            }
        }
    }
}

impl std::error::Error for NormalizeError {}

/// Normalize a QAIL `SELECT` into a canonical representation.
pub fn normalize_select(qail: &Qail) -> Result<NormalizedSelect, NormalizeError> {
    NormalizedSelect::try_from(qail)
}

impl TryFrom<&Qail> for NormalizedSelect {
    type Error = NormalizeError;

    fn try_from(qail: &Qail) -> Result<Self, Self::Error> {
        if qail.action != Action::Get {
            return Err(NormalizeError::UnsupportedAction(qail.action));
        }

        reject_unsupported_select_features(qail)?;

        let mut filters = Vec::new();
        let mut order_by = Vec::new();
        let mut limit = None;
        let mut offset = None;

        for cage in &qail.cages {
            match &cage.kind {
                CageKind::Filter => filters.push(FilterClause {
                    logical_op: cage.logical_op,
                    conditions: cage.conditions.clone(),
                }),
                CageKind::Sort(order) => {
                    for condition in &cage.conditions {
                        order_by.push(OrderByItem {
                            expr: condition.left.clone(),
                            order: *order,
                        });
                    }
                }
                CageKind::Limit(value) => {
                    if limit.replace(*value).is_some() {
                        return Err(NormalizeError::DuplicateClause("LIMIT"));
                    }
                }
                CageKind::Offset(value) => {
                    if offset.replace(*value).is_some() {
                        return Err(NormalizeError::DuplicateClause("OFFSET"));
                    }
                }
                CageKind::Payload => {
                    return Err(NormalizeError::UnsupportedFeature("payload cages"));
                }
                CageKind::Sample(_) => {
                    return Err(NormalizeError::UnsupportedFeature("sample cages"));
                }
                CageKind::Qualify => {
                    return Err(NormalizeError::UnsupportedFeature("QUALIFY cages"));
                }
                CageKind::Partition => {
                    return Err(NormalizeError::UnsupportedFeature("GROUP BY cages"));
                }
            }
        }

        let columns = if qail.columns.is_empty() {
            vec![Expr::Star]
        } else {
            qail.columns.clone()
        };

        let joins = qail
            .joins
            .iter()
            .map(|join| NormalizedJoin {
                table: join.table.clone(),
                kind: join.kind.clone(),
                on: join.on.clone(),
                on_true: join.on_true,
            })
            .collect();

        Ok(Self {
            table: qail.table.clone(),
            columns,
            joins,
            filters,
            order_by,
            limit,
            offset,
        })
    }
}

impl NormalizedSelect {
    /// Apply a deterministic cleanup rewrite that preserves the supported-subset semantics.
    ///
    /// Cleanup rules:
    /// - merge all `AND` filter clauses into one clause
    /// - merge all `OR` filter clauses into one clause
    /// - remove empty filter clauses
    /// - sort and dedupe conditions in filter and join ON clauses
    /// - dedupe repeated ORDER BY items while preserving the first occurrence
    pub fn cleaned(&self) -> Self {
        let mut cleaned = self.clone();

        for join in &mut cleaned.joins {
            if join.on_true {
                join.on = None;
            } else if let Some(on) = &mut join.on {
                *on = dedupe_conditions_sorted(std::mem::take(on));
            }
        }

        let mut and_conditions = Vec::new();
        let mut or_conditions = Vec::new();
        for filter in &cleaned.filters {
            match filter.logical_op {
                LogicalOp::And => and_conditions.extend(filter.conditions.clone()),
                LogicalOp::Or => or_conditions.extend(filter.conditions.clone()),
            }
        }

        and_conditions = dedupe_conditions_sorted(and_conditions);
        or_conditions = dedupe_conditions_sorted(or_conditions);

        cleaned.filters.clear();
        if !and_conditions.is_empty() {
            cleaned.filters.push(FilterClause {
                logical_op: LogicalOp::And,
                conditions: and_conditions,
            });
        }
        if !or_conditions.is_empty() {
            cleaned.filters.push(FilterClause {
                logical_op: LogicalOp::Or,
                conditions: or_conditions,
            });
        }

        cleaned.order_by = dedupe_order_by_stable(std::mem::take(&mut cleaned.order_by));

        cleaned
    }

    /// Return a canonicalized clone for structural comparison.
    ///
    /// This only reorders semantically commutative components:
    /// - condition order within a filter clause
    /// - condition order within a join `ON` conjunction
    ///
    /// It intentionally preserves the order of:
    /// - projection columns
    /// - joins
    /// - filter clauses
    /// - ORDER BY items
    pub fn canonicalized(&self) -> Self {
        self.cleaned()
    }

    /// Compare two normalized queries under the supported-subset semantics.
    pub fn equivalent_shape(&self, other: &Self) -> bool {
        self.canonicalized() == other.canonicalized()
    }

    /// Lower the normalized form back into a canonical QAIL `SELECT`.
    pub fn to_qail(&self) -> Qail {
        let mut qail = Qail {
            action: Action::Get,
            table: self.table.clone(),
            columns: self.columns.clone(),
            joins: self
                .joins
                .iter()
                .map(|join| Join {
                    table: join.table.clone(),
