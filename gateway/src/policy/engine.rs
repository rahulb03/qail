use std::{collections::BTreeSet, fs};

use qail_core::ast::{
    Action, Cage, CageKind, Condition, ConflictAction, Expr, FromSource, GroupByMode, Join,
    JoinKind, LogicalOp, MergeAction, MergeSource, Operator, Qail, Value,
};

use crate::auth::AuthContext;
use crate::config::parse_config_yaml;
use crate::error::GatewayError;

use super::{OperationType, PolicyConfig, PolicyDef, PolicyEngine};

impl PolicyEngine {
    /// Create an empty policy engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Load policies from a YAML configuration file.
    pub fn load_from_file(&mut self, path: &str) -> Result<(), GatewayError> {
        let content = fs::read_to_string(path)
            .map_err(|e| GatewayError::Config(format!("Failed to read policy file: {}", e)))?;

        let config: PolicyConfig = parse_config_yaml(&content)
            .map_err(|e| GatewayError::Config(format!("Failed to parse policy file: {}", e)))?;

        self.policies = config.policies;
        self.channel_policies = config.channel_policies;
        tracing::info!(
            "Loaded {} policies and {} channel policies from {}",
            self.policies.len(),
            self.channel_policies.len(),
            path
        );

        for policy in &self.policies {
            tracing::debug!(
                "Policy '{}': table={}, filter={:?}, role={:?}",
                policy.name,
                policy.table,
                policy.filter,
                policy.role
            );
        }

        Ok(())
    }

    /// Register an additional policy definition.
    pub fn add_policy(&mut self, policy: PolicyDef) {
        self.policies.push(policy);
    }

    /// Register an additional channel policy definition.
    pub fn add_channel_policy(&mut self, policy: super::ChannelPolicyDef) {
        self.channel_policies.push(policy);
    }

    /// Whether any channel policies are configured (i.e. subscribe is gated).
    pub fn has_channel_policies(&self) -> bool {
        !self.channel_policies.is_empty()
    }

    /// Authorize a manual `subscribe` fragment for `auth`.
    ///
    /// No channel policies configured → allowed (compatibility). Otherwise
    /// the fragment must match at least one policy whose role requirement
    /// `auth` satisfies; anything else is denied before LISTEN.
    pub fn authorize_channel(
        &self,
        auth: &AuthContext,
        fragment: &str,
    ) -> Result<(), GatewayError> {
        if self.channel_policies.is_empty() {
            return Ok(());
        }
        let mut considered = Vec::new();
        for policy in &self.channel_policies {
            if let Some(ref required_role) = policy.role
                && !auth.role.eq_ignore_ascii_case(required_role)
            {
                continue;
            }
            considered.push(policy.name.as_str());
            let segments = Self::expand_channel_pattern(&policy.pattern, auth);
            if channel_segments_match(&segments, fragment) {
                return Ok(());
            }
        }
        Err(GatewayError::AccessDenied(format!(
            "Channel '{}' not allowed by channel policies {:?}",
            fragment, considered
        )))
    }

    /// Expand `$user_id` / `$tenant_id` / `$role` / claim placeholders in a
    /// channel pattern into match segments.
    ///
    /// Only `*` written in the operator-authored pattern is a wildcard. A
    /// substituted value is always a [`ChannelSegment::Literal`] — a claim of
    /// `user_id = "*"` must match the fragment `chat_*_x`, never every chat.
    fn expand_channel_pattern(pattern: &str, auth: &AuthContext) -> Vec<ChannelSegment> {
        let mut replacements = vec![
            ("$user_id".to_string(), auth.user_id.clone()),
            ("$role".to_string(), auth.role.clone()),
        ];
        if let Some(ref tid) = auth.tenant_id {
            replacements.push(("$tenant_id".to_string(), tid.clone()));
        }
        for (key, value) in &auth.claims {
            if matches!(key.as_str(), "user_id" | "role" | "tenant_id") {
                continue;
            }
            if let serde_json::Value::String(s) = value {
                replacements.push((format!("${}", key), s.clone()));
            }
        }
        Self::channel_pattern_segments(pattern, &replacements)
    }

    /// Tokenize a channel pattern: operator text becomes literal runs and
    /// `*` wildcards; placeholders expand to literal runs by longest KNOWN key
    /// (so `chat_$user_id_*` reads `$user_id` then a literal `_`; the SQL
    /// filter tokenizer would treat `_` as part of the name). Unknown `$...`
    /// runs stay literal and can never match a real id.
    fn channel_pattern_segments(
        pattern: &str,
        replacements: &[(String, String)],
    ) -> Vec<ChannelSegment> {
        let mut segments: Vec<ChannelSegment> = Vec::new();
        let mut literal = String::new();
        let mut rest = pattern;
        while !rest.is_empty() {
            if let Some(tail) = rest.strip_prefix('*') {
                if !literal.is_empty() {
                    segments.push(ChannelSegment::Literal(std::mem::take(&mut literal)));
                }
                if !matches!(segments.last(), Some(ChannelSegment::Star)) {
                    segments.push(ChannelSegment::Star);
                }
                rest = tail;
                continue;
            }
            if rest.starts_with('$') {
                let hit = replacements
                    .iter()
                    .filter(|(key, _)| rest.starts_with(key.as_str()))
                    .max_by_key(|(key, _)| key.len());
                match hit {
                    Some((key, value)) => {
                        literal.push_str(value);
                        rest = &rest[key.len()..];
                    }
                    None => {
                        literal.push('$');
                        rest = &rest[1..];
                    }
                }
                continue;
            }
            let Some(ch) = rest.chars().next() else {
                break;
            };
            literal.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
        if !literal.is_empty() {
            segments.push(ChannelSegment::Literal(literal));
        }
        segments
    }

    /// Evaluate all matching policies for a given auth context and command,
    /// injecting filters and column restrictions into the AST.
    ///
    /// # Arguments
    ///
    /// * `auth` — Authenticated user context (role, operator, agent).
    /// * `cmd` — Mutable Qail AST command to inject policy filters into.
    pub fn apply_policies(&self, auth: &AuthContext, cmd: &mut Qail) -> Result<(), GatewayError> {
        self.apply_policies_inner(auth, cmd)
    }

    fn table_ref_name_and_qualifier(table_ref: &str) -> (String, String) {
        let parts: Vec<&str> = table_ref.split_whitespace().collect();
        match parts.as_slice() {
            [] => (String::new(), String::new()),
            [table] => (
                table.trim_matches('"').to_string(),
                table.trim_matches('"').to_string(),
            ),
            [table, alias] => (
                table.trim_matches('"').to_string(),
                alias.trim_matches('"').to_string(),
            ),
            [table, as_kw, alias, ..] if as_kw.eq_ignore_ascii_case("as") => (
                table.trim_matches('"').to_string(),
                alias.trim_matches('"').to_string(),
            ),
            [table, alias, ..] => (
                table.trim_matches('"').to_string(),
                alias.trim_matches('"').to_string(),
            ),
        }
    }

    fn qualify_condition_left(condition: &mut Condition, qualifier: &str) {
        if let Expr::Named(name) = &condition.left
            && !name.contains('.')
        {
            condition.left = Expr::Named(format!("{}.{}", qualifier, name));
