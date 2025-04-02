use super::AuthContext;
use std::collections::HashMap;

fn has_truthy_claim(claims: &HashMap<String, serde_json::Value>, key: &str) -> bool {
    let Some(value) = claims.get(key) else {
        return false;
    };
    match value {
        serde_json::Value::Bool(v) => *v,
        serde_json::Value::Number(v) => v.as_u64() == Some(1),
        serde_json::Value::String(v) => {
            let normalized = v.trim().to_ascii_lowercase();
            normalized == "true" || normalized == "1" || normalized == "yes"
        }
        _ => false,
    }
}

impl AuthContext {
    /// Create an unauthenticated anonymous context.
    pub fn anonymous() -> Self {
        Self {
            user_id: "anonymous".to_string(),
            role: "anonymous".to_string(),
            tenant_id: None,
            claims: HashMap::new(),
        }
    }

    /// Create a denied auth context for invalid credentials.
    ///
    /// Unlike `anonymous()`, this signals that the client *attempted*
    /// authentication but failed — downstream handlers / RLS should
    /// reject the request outright.
    pub fn denied() -> Self {
        Self {
            user_id: "denied".to_string(),
            role: "denied".to_string(),
            tenant_id: None,
            claims: HashMap::new(),
        }
    }

    /// Check whether the user holds the given role.
    pub fn has_role(&self, role: &str) -> bool {
        self.role == role
    }

    /// Returns `true` when the caller has an explicit platform-admin grant.
    ///
    /// This is intentionally fail-closed:
    /// - role must be `administrator` (case-insensitive)
    /// - tenant scope must be empty
    /// - JWT must explicitly assert platform admin via
    ///   `platform_admin=true`
    pub fn is_platform_admin(&self) -> bool {
        self.role.eq_ignore_ascii_case("administrator")
            && self.tenant_id.as_deref().is_none_or(str::is_empty)
            && self.has_platform_admin_claim()
    }

    /// Returns `true` when JWT claims explicitly grant platform-admin authority.
    pub fn has_platform_admin_claim(&self) -> bool {
        has_truthy_claim(&self.claims, "platform_admin")
    }

    /// Returns `true` when the caller can execute branch virtualization APIs.
    ///
    /// Branch metadata tables are global (not tenant-scoped), so this path is
    /// restricted to platform administrators only.
    pub fn can_use_branching(&self) -> bool {
        self.is_platform_admin()
    }

    /// Returns `true` when the caller can run EXPLAIN ANALYZE.
    ///
    /// Uses canonical platform-admin semantics only.
    pub fn can_run_explain_analyze(&self) -> bool {
        self.is_platform_admin()
    }

    /// Returns `true` if the context represents a real (non-anonymous) user.
    pub fn is_authenticated(&self) -> bool {
        !self.user_id.is_empty() && self.user_id != "anonymous" && self.user_id != "denied"
    }

    /// Returns `true` if the context represents a denied (invalid credentials) user.
    pub fn is_denied(&self) -> bool {
        self.role == "denied"
    }

    /// Extract JWT expiration (`exp`) Unix timestamp from claims when present.
    pub fn token_expiry_unix(&self) -> Option<i64> {
        let exp = self.claims.get("exp")?;
        match exp {
            serde_json::Value::Number(n) => n
                .as_i64()
                .or_else(|| n.as_u64().and_then(|v| i64::try_from(v).ok())),
            serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }
