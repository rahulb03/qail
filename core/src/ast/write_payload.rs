//! INSERT/UPDATE payload rules shared by the SQL transpiler and the native
//! PostgreSQL encoder, so a preview names the same columns and values that
//! execution binds.
//!
//! Values come from the first `Payload` cage, never from whichever cage is
//! first. Target columns come from `Qail::columns` when present; otherwise a
//! named payload (`set_value`) supplies them. A positional payload (`values`)
//! carries `$N` placeholder names that are never column names.

use std::collections::HashSet;

use crate::ast::{Cage, CageKind, Condition, Expr, Qail};

/// How a payload cage names its values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadShape {
    /// No values.
    Empty,
    /// Every value is a `$N` placeholder from `values([...])`.
    Positional,
    /// Every value is named by its target column (`set_value`).
    Named,
    /// Both kinds; never valid.
    Mixed,
}

/// Whether `expr` is a `$N` positional payload name.
pub fn is_positional_placeholder(expr: &Expr) -> bool {
    let Expr::Named(name) = expr else {
        return false;
    };
    name.strip_prefix('$')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Classify the payload conditions of a write.
pub fn payload_shape(conditions: &[Condition]) -> PayloadShape {
    let mut saw_positional = false;
    let mut saw_named = false;

    for condition in conditions {
        if is_positional_placeholder(&condition.left) {
            saw_positional = true;
        } else {
            saw_named = true;
        }
    }

    match (saw_positional, saw_named) {
        (false, false) => PayloadShape::Empty,
        (true, false) => PayloadShape::Positional,
        (false, true) => PayloadShape::Named,
        (true, true) => PayloadShape::Mixed,
    }
}

/// The payload cage a write reads its values from.
pub fn payload_cage(cmd: &Qail) -> Option<&Cage> {
    cmd.cages.iter().find(|cage| cage.kind == CageKind::Payload)
}

/// Explicit write target columns. The text parser fills `columns` with a lone
/// `*` when no `fields` clause is given (`set users values a = 1`); that is a
/// default projection, not a target list.
pub fn explicit_write_columns(cmd: &Qail) -> &[Expr] {
    match cmd.columns.as_slice() {
        [Expr::Star] => &[],
        columns => columns,
    }
}

/// INSERT target columns. Empty means no column list: PostgreSQL then fills
/// columns in table order.
pub fn insert_columns(cmd: &Qail) -> Vec<&Expr> {
    let explicit = explicit_write_columns(cmd);
    if !explicit.is_empty() {
        return explicit.iter().collect();
    }
    match payload_cage(cmd) {
        Some(cage) if payload_shape(&cage.conditions) == PayloadShape::Named => cage
            .conditions
            .iter()
            .map(|condition| &condition.left)
            .collect(),
        _ => Vec::new(),
    }
}

/// The INSERT VALUES row; each condition's `value` is one column value.
pub fn insert_values(cmd: &Qail) -> &[Condition] {
    payload_cage(cmd).map_or(&[], |cage| cage.conditions.as_slice())
}

/// UPDATE SET pairs: explicit columns pair with payload values by position,
/// otherwise each named payload condition assigns its own column.
pub fn update_assignments(cmd: &Qail) -> Vec<(&Expr, &Condition)> {
    let Some(cage) = payload_cage(cmd) else {
        return Vec::new();
    };
    let explicit = explicit_write_columns(cmd);
    if explicit.is_empty() {
        cage.conditions
            .iter()
            .map(|condition| (&condition.left, condition))
            .collect()
    } else {
        explicit.iter().zip(cage.conditions.iter()).collect()
    }
}

/// Column-name check without identifier syntax rules: a write target must be
/// `Expr::Named`. Returns the folded name used for duplicate detection.
pub fn simple_write_column(field: &str, expr: &Expr) -> Result<String, String> {
    match expr {
        Expr::Named(name) => Ok(name.to_ascii_lowercase()),
        _ => Err(format!("{field} must be a simple column identifier")),
