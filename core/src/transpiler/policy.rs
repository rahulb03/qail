//! Policy Transpiler — converts AST-native RLS policies to SQL.
//!
//! Generates `CREATE POLICY`, `DROP POLICY`, `ALTER TABLE ... ENABLE ROW LEVEL SECURITY`,
//! and `ALTER TABLE ... FORCE ROW LEVEL SECURITY` from typed AST structures.

use crate::migrate::alter::{AlterOp, AlterTable};
use crate::migrate::policy::RlsPolicy;
use crate::migrate::schema::CheckExpr;
use crate::transpiler::traits::{escape_identifier, escape_sql_string_literal};

fn contains_unquoted_statement_delimiter(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0 {
            return true;
        }

        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }

        if in_double {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b';' => return true,
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => return true,
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => return true,
            _ => {}
        }
        i += 1;
    }

    false
}

fn checked_sql_expr_fragment(expr: &str, context: &str) -> Result<String, String> {
    let expr = expr.trim();
    if expr.is_empty() || expr.contains('\0') || contains_unquoted_statement_delimiter(expr) {
        return Err(format!("/* ERROR: Invalid {context} */"));
    }
    Ok(expr.to_string())
}

fn checked_check_cast(cast: &str) -> Result<String, String> {
    let cast = cast.trim();
    if cast.is_empty()
        || cast.contains('\0')
        || contains_unquoted_statement_delimiter(cast)
        || !cast
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ' '))
    {
        return Err("/* ERROR: Invalid check expression */".to_string());
    }
    Ok(cast.to_string())
}

fn check_text_literal_with_cast(value: &str, cast: &Option<String>) -> Result<String, String> {
    let literal = format!("'{}'", escape_sql_string_literal(value));
    match cast {
        Some(cast) => Ok(format!("{literal}::{}", checked_check_cast(cast)?)),
        None => Ok(literal),
    }
}

fn policy_expr_to_sql(expr: &impl std::fmt::Display) -> Result<String, String> {
    checked_sql_expr_fragment(&expr.to_string(), "policy expression")
}

/// Transpile an `RlsPolicy` to a `CREATE POLICY` SQL statement.
///
/// Expression nodes are transpiled via their `Display` impl —
/// QAIL speaks AST, the transpiler speaks SQL.
///
/// # Example
/// ```
/// use qail_core::migrate::policy::{RlsPolicy, tenant_check};
/// use qail_core::transpiler::policy::create_policy_sql;
///
/// let policy = RlsPolicy::create("orders_isolation", "orders")
///     .for_all()
///     .using(tenant_check("tenant_id", "app.current_tenant_id", "uuid"))
///     .with_check(tenant_check("tenant_id", "app.current_tenant_id", "uuid"));
///
/// let sql = create_policy_sql(&policy);
/// assert!(sql.contains("CREATE POLICY"));
/// assert!(sql.contains("tenant_id"));
/// ```
pub fn create_policy_sql(policy: &RlsPolicy) -> String {
    let mut sql = format!(
        "CREATE POLICY {} ON {}",
        escape_identifier(&policy.name),
        escape_identifier(&policy.table),
    );

    // AS PERMISSIVE / RESTRICTIVE (only emit if restrictive, permissive is default)
    if policy.permissiveness == crate::migrate::policy::PolicyPermissiveness::Restrictive {
        sql.push_str(" AS RESTRICTIVE");
    }

    // FOR ALL / SELECT / INSERT / UPDATE / DELETE
    sql.push_str(&format!(" FOR {}", policy.target));

    // TO role[, role...]
    if policy.validate_roles().is_err() {
        return "/* ERROR: Invalid policy role list */".to_string();
    }
    if let Some(role) = &policy.role {
        sql.push_str(&format!(" TO {}", escape_identifier(role)));
        for role in &policy.additional_roles {
            sql.push_str(&format!(", {}", escape_identifier(role)));
        }
    }

    // USING (expr)
    if let Some(expr) = &policy.using {
        let Ok(expr) = policy_expr_to_sql(expr) else {
            return "/* ERROR: Invalid policy expression */".to_string();
        };
        sql.push_str(&format!(" USING ({expr})"));
    }

    // WITH CHECK (expr)
    if let Some(expr) = &policy.with_check {
        let Ok(expr) = policy_expr_to_sql(expr) else {
            return "/* ERROR: Invalid policy expression */".to_string();
        };
        sql.push_str(&format!(" WITH CHECK ({expr})"));
    }

    sql
}

/// Transpile an `RlsPolicy` to a `DROP POLICY` SQL statement.
pub fn drop_policy_sql(policy_name: &str, table: &str) -> String {
    format!(
        "DROP POLICY IF EXISTS {} ON {}",
        escape_identifier(policy_name),
        escape_identifier(table),
    )
}

/// Convert a `CheckExpr` AST node to SQL.
fn check_expr_to_sql(expr: &CheckExpr) -> Result<String, String> {
    match expr {
        CheckExpr::GreaterThan { column, value } => {
            Ok(format!("{} > {}", escape_identifier(column), value))
        }
        CheckExpr::GreaterOrEqual { column, value } => {
            Ok(format!("{} >= {}", escape_identifier(column), value))
        }
        CheckExpr::LessThan { column, value } => {
            Ok(format!("{} < {}", escape_identifier(column), value))
        }
        CheckExpr::LessOrEqual { column, value } => {
            Ok(format!("{} <= {}", escape_identifier(column), value))
        }
        CheckExpr::Between { column, low, high } => Ok(format!(
            "{} BETWEEN {} AND {}",
            escape_identifier(column),
            low,
            high
        )),
        CheckExpr::In { column, values } => {
            let vals: Vec<String> = values
                .iter()
                .map(|v| format!("'{}'", escape_sql_string_literal(v)))
                .collect();
            Ok(format!(
                "{} IN ({})",
                escape_identifier(column),
                vals.join(", ")
            ))
        }
        CheckExpr::InIntegers { column, values } => Ok(format!(
            "{} IN ({})",
            escape_identifier(column),
            values
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
        CheckExpr::CompareColumns {
            left_column,
            op,
            right_column,
        } => Ok(format!(
            "{} {} {}",
            escape_identifier(left_column),
            op.as_sql_str(),
            escape_identifier(right_column)
        )),
        CheckExpr::TextCompare { column, op, value } => Ok(format!(
            "{} {} '{}'",
            escape_identifier(column),
            op.as_sql_str(),
            escape_sql_string_literal(value)
        )),
