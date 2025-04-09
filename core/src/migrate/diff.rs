//! Schema Diff Visitor
//!
//! Computes the difference between two schemas and generates Qail operations.
//! Now with intent-awareness from MigrationHint.

use super::schema::{
    Generated, MigrationHint, Schema, check_expr_to_sql, foreign_key_to_sql,
    generated_column_constraint, index_method_str, multi_column_fk_to_alter_command,
};
use super::types::ColumnType;
use crate::ast::{Action, Constraint, Expr, IndexDef, Qail};
use std::collections::BTreeSet;

/// Return unsupported non-table object families present in a schema.
///
/// State-based diff currently covers table/index/migration-hint operations only.
fn unsupported_state_diff_features(schema: &Schema) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    if !schema.extensions.is_empty() {
        out.insert("extensions");
    }
    if !schema.comments.is_empty() {
        out.insert("comments");
    }
    if !schema.sequences.is_empty() {
        out.insert("sequences");
    }
    if !schema.enums.is_empty() {
        out.insert("enums");
    }
    if !schema.views.is_empty() {
        out.insert("views");
    }
    if !schema.functions.is_empty() {
        out.insert("functions");
    }
    if !schema.triggers.is_empty() {
        out.insert("triggers");
    }
    if !schema.grants.is_empty() {
        out.insert("grants");
    }
    if !schema.policies.is_empty() {
        out.insert("policies");
    }
    if !schema.resources.is_empty() {
        out.insert("resources");
    }
    if !schema.unsupported.is_empty() {
        out.insert("objects marked unsupported by pull");
    }
    out
}

/// Constraints the state diff would have to create but cannot express:
/// NOT VALID / NOT ENFORCED state on an added FK or CHECK, and any EXCLUDE
/// constraint that is not identical on both sides.
fn unsupported_constraint_state_changes(source: &Schema, target: &Schema) -> Vec<String> {
    let mut changes = Vec::new();
    let mut table_names = target.tables.keys().collect::<Vec<_>>();
    table_names.sort();
    for table_name in table_names {
        let target_table = &target.tables[table_name];
        let source_table = source.tables.get(table_name);
        for col in &target_table.columns {
            let existed =
                source_table.is_some_and(|t| t.columns.iter().any(|c| c.name == col.name));
            if existed {
                continue;
            }
            if col
                .foreign_key
                .as_ref()
                .is_some_and(|fk| fk.options.not_valid || fk.options.not_enforced)
            {
                changes.push(format!(
                    "{}.{} (NOT VALID/NOT ENFORCED foreign key)",
                    table_name, col.name
                ));
            }
            if col.checks().any(|check| check.has_state()) {
                changes.push(format!(
                    "{}.{} (NOT VALID/NOT ENFORCED CHECK)",
                    table_name, col.name
                ));
            }
        }
        if source_table.is_none()
            && target_table
                .multi_column_fks
                .iter()
                .any(|fk| fk.options.not_valid || fk.options.not_enforced)
        {
            changes.push(format!(
                "{} (NOT VALID/NOT ENFORCED foreign key)",
                table_name
            ));
        }
        let source_exclusions = source_table.map(|t| t.exclusions.as_slice()).unwrap_or(&[]);
        if target_table.exclusions != source_exclusions {
            changes.push(format!("{} (EXCLUDE constraints)", table_name));
        }
    }
    for (table_name, source_table) in &source.tables {
        if !target.tables.contains_key(table_name) && !source_table.exclusions.is_empty() {
            changes.push(format!("{} (EXCLUDE constraints)", table_name));
        }
    }
    changes.sort();
    changes.dedup();
    changes
}

fn unconfirmed_drop_hints(schema: &Schema) -> Vec<String> {
    let mut hints = schema
        .migrations
        .iter()
        .filter_map(|hint| match hint {
            MigrationHint::Drop {
                target,
                confirmed: false,
            } => Some(target.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    hints.sort();
    hints
}

fn validate_schema_for_state_diff(label: &str, schema: &Schema) -> Result<(), String> {
    schema.validate().map_err(|errors| {
        format!(
            "State-based diff cannot use invalid {label} schema:\n{}",
            errors.join("\n")
        )
    })
}

fn existing_column_check_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        let old_column_names = old_table
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let new_column_names = new_table
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let existing_column_names = old_column_names
            .intersection(&new_column_names)
            .copied()
            .collect::<std::collections::BTreeSet<_>>();

        let old_checks = table_check_signatures(old_table, &existing_column_names);
        let new_checks = table_check_signatures(new_table, &existing_column_names);

        for (signature, columns) in &new_checks {
            if !old_checks.contains_key(signature) {
                changes.push(format!(
                    "{}.{} (new CHECK not present in old schema: {})",
                    table_name,
                    columns.join("|"),
                    signature
                ));
            }
        }

        for (signature, columns) in &old_checks {
            if !new_checks.contains_key(signature) {
                changes.push(format!(
                    "{}.{} (old CHECK not present in new schema: {})",
                    table_name,
                    columns.join("|"),
                    signature
                ));
            }
        }
    }

    changes.sort();
    changes.dedup();
    changes
}

fn table_check_signatures(
    table: &super::schema::Table,
    existing_column_names: &std::collections::BTreeSet<&str>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut signatures = std::collections::BTreeMap::<String, Vec<String>>::new();
    for column in table
        .columns
        .iter()
        .filter(|column| existing_column_names.contains(column.name.as_str()))
    {
        for signature in check_signatures(column) {
            signatures
                .entry(signature)
                .or_default()
                .push(column.name.clone());
        }
    }
    signatures
}

fn existing_column_foreign_key_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            let Some(old_col) = old_table
                .columns
                .iter()
                .find(|old_col| old_col.name == new_col.name)
            else {
                continue;
            };

            if foreign_key_signature(&old_col.foreign_key)
                != foreign_key_signature(&new_col.foreign_key)
            {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn removed_or_changed_multi_column_foreign_keys(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, old_table) in &old.tables {
        let Some(new_table) = new.tables.get(table_name) else {
            continue;
        };

        for old_fk in &old_table.multi_column_fks {
            if !new_table.multi_column_fks.contains(old_fk) {
                changes.push(format!(
                    "{}.{}",
                    table_name,
                    multi_column_fk_signature(old_fk)
                ));
            }
        }
    }

    changes.sort();
    changes
}

fn added_multi_column_foreign_keys_on_existing_tables(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_fk in &new_table.multi_column_fks {
            if !old_table.multi_column_fks.contains(new_fk) {
                changes.push(format!(
                    "{}.{}",
                    table_name,
                    multi_column_fk_signature(new_fk)
                ));
            }
        }
    }

    changes.sort();
    changes.dedup();
    changes
}

fn existing_column_unique_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            let Some(old_col) = old_table
                .columns
                .iter()
                .find(|old_col| old_col.name == new_col.name)
            else {
                continue;
            };

            if old_col.unique != new_col.unique {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

/// Tables present on both sides whose temporal keys differ; `diff_schemas`
/// only creates them with a table.
fn existing_table_temporal_key_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes: Vec<String> = new
        .tables
        .iter()
        .filter_map(|(name, new_table)| {
            let old_table = old.tables.get(name)?;
            (old_table.temporal_keys != new_table.temporal_keys).then(|| name.clone())
        })
        .collect();
    changes.sort();
    changes
}

fn existing_column_primary_key_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            let Some(old_col) = old_table
                .columns
                .iter()
                .find(|old_col| old_col.name == new_col.name)
            else {
                continue;
            };

            if old_col.primary_key != new_col.primary_key {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn existing_column_set_not_null_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            let Some(old_col) = old_table
                .columns
                .iter()
                .find(|old_col| old_col.name == new_col.name)
            else {
                continue;
            };

            if old_col.nullable && !new_col.nullable && !new_col.primary_key {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn existing_column_generated_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            let Some(old_col) = old_table
                .columns
                .iter()
                .find(|old_col| old_col.name == new_col.name)
            else {
                continue;
            };

            if generated_signature(old_col) != generated_signature(new_col) {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn unsupported_existing_column_type_diffs(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            let Some(old_col) = old_table
                .columns
                .iter()
                .find(|old_col| old_col.name == new_col.name)
            else {
                continue;
            };

            if !column_types_equivalent_for_diff(&old_col.data_type, &new_col.data_type)
                && !is_safe_existing_column_type_change(&old_col.data_type, &new_col.data_type)
            {
                changes.push(format!(
                    "{}.{} ({} -> {})",
                    table_name,
                    new_col.name,
                    old_col.data_type.to_pg_type(),
                    new_col.data_type.to_pg_type()
                ));
            }
        }
    }

    changes.sort();
    changes
}

fn is_safe_existing_column_type_change(old: &ColumnType, new: &ColumnType) -> bool {
    if column_types_equivalent_for_diff(old, new) {
        return true;
    }

    if is_serial_pseudo_type(old) || is_serial_pseudo_type(new) {
        return false;
    }

    match (old, new) {
        (ColumnType::Int, ColumnType::BigInt) => true,
        (old, ColumnType::Text) if is_unbounded_character_type(old) => true,
        (ColumnType::Text, ColumnType::Varchar(None)) => true,
        (ColumnType::Varchar(None), ColumnType::Text) => true,
        (ColumnType::Varchar(Some(old_len)), ColumnType::Varchar(Some(new_len))) => {
            new_len >= old_len
        }
        (ColumnType::Varchar(Some(_)), ColumnType::Varchar(None)) => true,
        (ColumnType::Decimal(Some(_)), ColumnType::Decimal(None)) => true,
        (
            ColumnType::Decimal(Some((old_precision, old_scale))),
            ColumnType::Decimal(Some((new_precision, new_scale))),
        ) => {
            let old_integer_digits = old_precision.saturating_sub(*old_scale);
            let new_integer_digits = new_precision.saturating_sub(*new_scale);
            new_integer_digits >= old_integer_digits && new_scale >= old_scale
        }
        (old, ColumnType::Int | ColumnType::BigInt) if is_smallint_type(old) => true,
        _ => false,
    }
}

fn column_types_equivalent_for_diff(old: &ColumnType, new: &ColumnType) -> bool {
    if old == new {
        return true;
    }

    match (old, new) {
        (ColumnType::Array(old_inner), ColumnType::Array(new_inner)) => {
            column_types_equivalent_for_diff(old_inner, new_inner)
        }
        (ColumnType::Enum { name: old_name, .. }, ColumnType::Enum { name: new_name, .. })
        | (ColumnType::Enum { name: old_name, .. }, ColumnType::Range(new_name))
        | (ColumnType::Range(old_name), ColumnType::Enum { name: new_name, .. })
        | (ColumnType::Range(old_name), ColumnType::Range(new_name)) => {
            old_name.eq_ignore_ascii_case(new_name)
        }
        _ => false,
    }
}

fn is_serial_pseudo_type(ty: &ColumnType) -> bool {
    matches!(ty, ColumnType::Serial | ColumnType::BigSerial)
}

fn is_unbounded_character_type(ty: &ColumnType) -> bool {
    matches!(ty, ColumnType::Varchar(_) | ColumnType::Text)
}

fn is_smallint_type(ty: &ColumnType) -> bool {
    matches!(ty, ColumnType::Range(name) if name.eq_ignore_ascii_case("SMALLINT"))
}

fn new_column_primary_key_additions(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            if new_col.primary_key
                && !old_table
                    .columns
                    .iter()
                    .any(|old_col| old_col.name == new_col.name)
            {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn new_serial_pseudo_type_column_additions(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            if is_serial_pseudo_type(&new_col.data_type)
                && !old_table
                    .columns
                    .iter()
                    .any(|old_col| old_col.name == new_col.name)
            {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn new_required_column_additions_without_value(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in &new_table.columns {
            if !new_col.nullable
                && !new_col.primary_key
                && !column_has_value_source(new_col)
                && !old_table
                    .columns
                    .iter()
                    .any(|old_col| old_col.name == new_col.name)
            {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn new_unique_column_additions_with_value(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in new_columns(old_table, new_table) {
            if new_col.unique && column_has_value_source(new_col) {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn new_foreign_key_column_additions_with_value(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in new_columns(old_table, new_table) {
            if new_col.foreign_key.is_some() && column_has_value_source(new_col) {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }

    changes.sort();
    changes
}

fn new_check_column_additions_requiring_validation(old: &Schema, new: &Schema) -> Vec<String> {
    let mut changes = Vec::new();

    for (table_name, new_table) in &new.tables {
        let Some(old_table) = old.tables.get(table_name) else {
            continue;
        };

        for new_col in new_columns(old_table, new_table) {
            let checks = new_col.checks().collect::<Vec<_>>();
            if checks.is_empty() {
                continue;
            }

            if column_has_value_source(new_col)
                || checks
                    .iter()
                    .any(|check| check_expr_requires_existing_row_validation(&check.expr))
            {
                changes.push(format!("{}.{}", table_name, new_col.name));
            }
        }
    }
