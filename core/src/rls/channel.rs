//! Scoped LISTEN/NOTIFY channel names.
//!
//! The gateway never lets a WebSocket client LISTEN on a raw channel: a
//! `subscribe` request carries a *fragment* and the gateway derives the real
//! PostgreSQL channel from `(tenant_id, fragment)`. For a producer to reach
//! that subscriber it must emit NOTIFY on the identical derived name, so the
//! derivation lives here — one algorithm, consumed by the gateway listener and
//! by [`crate::Qail::notify_scoped`] — instead of being re-implemented in
//! application SQL.
//!
//! Two namespaces are reserved for the gateway's own live_query wake-ups and
//! are refused for manual subscription: [`LIVE_QUERY_TABLE_PREFIX`] and
//! [`LIVE_QUERY_COMPACT_PREFIX`].

use crate::rls::RlsContext;

/// PostgreSQL identifier limit (`NAMEDATALEN - 1`).
pub const PG_CHANNEL_MAX_BYTES: usize = 63;

/// Prefix of the per-table live_query wake-up channel.
pub const LIVE_QUERY_TABLE_PREFIX: &str = "qail_table_";

/// Prefix of the hashed fallback live_query channel (used when the
/// tenant-scoped name would exceed [`PG_CHANNEL_MAX_BYTES`]).
pub const LIVE_QUERY_COMPACT_PREFIX: &str = "qail_lq_";

/// Validate a client-supplied channel fragment.
///
/// ASCII alphanumeric, underscore and hyphen (UUIDs carry hyphens, and
/// `chat_<user-uuid>` is the canonical per-user pattern), non-empty, and
/// outside the gateway-reserved live_query namespaces. The gateway quotes
/// channel identifiers on LISTEN, so hyphens are safe.
pub fn validate_channel_fragment(fragment: &str) -> Result<(), String> {
    if fragment.is_empty() {
        return Err("Channel name cannot be empty".to_string());
    }
    if !fragment
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(
            "Invalid channel name — ASCII alphanumeric, underscores and hyphens only".to_string(),
        );
    }
    if fragment.starts_with(LIVE_QUERY_TABLE_PREFIX)
        || fragment.starts_with(LIVE_QUERY_COMPACT_PREFIX)
    {
        return Err(format!(
            "Channel name '{}' uses a reserved live_query namespace",
            fragment
        ));
    }
    Ok(())
}

fn validate_tenant_scope(tenant_id: &str) -> Result<(), String> {
    if tenant_id.is_empty() {
        return Err("Tenant identifier is required for scoped channel names".to_string());
    }
    if !tenant_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(
            "Tenant identifier contains unsupported characters for channel scoping".to_string(),
        );
    }
    Ok(())
}

fn ensure_pg_channel_name_limit(channel: &str) -> Result<(), String> {
    if channel.len() <= PG_CHANNEL_MAX_BYTES {
        return Ok(());
    }
    Err(format!(
        "Channel name too long for PostgreSQL LISTEN/NOTIFY ({} bytes > {} bytes)",
        channel.len(),
        PG_CHANNEL_MAX_BYTES
    ))
}

/// Which identity a channel is scoped under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelScope {
    /// Tenant-scoped (`t_` namespace).
    Tenant,
    /// User-scoped (`u_` namespace).
    User,
}

impl ChannelScope {
    fn prefix(self) -> &'static str {
        match self {
            ChannelScope::Tenant => "t",
            ChannelScope::User => "u",
        }
    }
}

/// `{scope}_{len}_{id}_{suffix}` — the scope tag keeps tenant `acme` and
/// user `acme` in different namespaces; the id length is an unambiguous
/// delimiter component (without it `("acme", "eu_orders")` and
/// `("acme_eu", "orders")` flatten to the same string).
fn scoped(scope: ChannelScope, id: &str, suffix: &str) -> Result<String, String> {
    validate_tenant_scope(id)?;
    Ok(format!("{}_{}_{}_{}", scope.prefix(), id.len(), id, suffix))
}

/// The PostgreSQL channel a manual `subscribe` with `fragment` listens on
/// under `tenant_id`. Producers NOTIFY on this exact name.
pub fn scoped_channel(tenant_id: &str, fragment: &str) -> Result<String, String> {
    scoped_channel_in(ChannelScope::Tenant, tenant_id, fragment)
}
