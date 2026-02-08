//! Static constructor methods for Qail.
//!
//! Methods like get(), set(), add(), del(), make(), etc.

use crate::ast::{Action, Qail};

impl Qail {
    /// SELECT — query rows.
    pub fn get(table: impl Into<String>) -> Self {
        Self {
            action: Action::Get,
            table: table.into(),
            ..Default::default()
        }
    }

    /// UPDATE — modify rows.
    pub fn set(table: impl Into<String>) -> Self {
        Self {
            action: Action::Set,
            table: table.into(),
            ..Default::default()
        }
    }

    /// DELETE — remove rows.
    pub fn del(table: impl Into<String>) -> Self {
        Self {
            action: Action::Del,
            table: table.into(),
            ..Default::default()
        }
    }

    /// INSERT — add rows.
    pub fn add(table: impl Into<String>) -> Self {
        Self {
            action: Action::Add,
            table: table.into(),
            ..Default::default()
        }
    }

    /// UPSERT — insert or update.
    ///
    /// SQL preview only: the qail-pg native encoder rejects `Put` because its
    /// DO UPDATE has no existing-row guard. Execute upserts with
    /// `Qail::add(..).on_conflict_update(..)`.
    pub fn put(table: impl Into<String>) -> Self {
        Self {
            action: Action::Put,
            table: table.into(),
            ..Default::default()
        }
    }

    /// MERGE — conditionally insert, update, delete, or do nothing.
    pub fn merge_into(table: impl Into<String>) -> Self {
        Self {
            action: Action::Merge,
            table: table.into(),
            ..Default::default()
        }
    }

    /// COPY … TO — export data.
    pub fn export(table: impl Into<String>) -> Self {
        Self {
            action: Action::Export,
            table: table.into(),
            ..Default::default()
        }
    }

    /// CREATE TABLE.
    pub fn make(table: impl Into<String>) -> Self {
        Self {
            action: Action::Make,
            table: table.into(),
            ..Default::default()
        }
    }

    /// TRUNCATE — empty a table.
    ///
    /// Takes only the table: any filter or other clause is rejected, never
    /// dropped. `with_rls` refuses it on a scoped table.
    pub fn truncate(table: impl Into<String>) -> Self {
        Self {
            action: Action::Truncate,
            table: table.into(),
            ..Default::default()
        }
    }

    /// EXPLAIN — show query plan.
    pub fn explain(table: impl Into<String>) -> Self {
        Self {
            action: Action::Explain,
            table: table.into(),
            ..Default::default()
        }
    }

    /// EXPLAIN ANALYZE — show query plan with execution stats.
    ///
    /// Executes the query; the explained query must be read-only.
    pub fn explain_analyze(table: impl Into<String>) -> Self {
        Self {
            action: Action::ExplainAnalyze,
            table: table.into(),
            ..Default::default()
        }
    }

    /// LOCK TABLE ... IN ACCESS EXCLUSIVE MODE.
    ///
    /// PostgreSQL accepts it only inside a transaction block. Takes only the
    /// table; `with_rls` refuses it on a scoped table.
    pub fn lock(table: impl Into<String>) -> Self {
        Self {
            action: Action::Lock,
            table: table.into(),
            ..Default::default()
        }
    }

    /// CREATE MATERIALIZED VIEW.
    pub fn create_materialized_view(name: impl Into<String>, query: Qail) -> Self {
        Self {
            action: Action::CreateMaterializedView,
            table: name.into(),
            source_query: Some(Box::new(query)),
            ..Default::default()
        }
    }

    /// REFRESH MATERIALIZED VIEW.
    pub fn refresh_materialized_view(name: impl Into<String>) -> Self {
        Self {
            action: Action::RefreshMaterializedView,
            table: name.into(),
            ..Default::default()
        }
    }

    /// DROP MATERIALIZED VIEW.
    pub fn drop_materialized_view(name: impl Into<String>) -> Self {
        Self {
            action: Action::DropMaterializedView,
            table: name.into(),
            ..Default::default()
        }
    }

    // PostgreSQL Pub/Sub (LISTEN/NOTIFY)

    /// Create a LISTEN command to subscribe to a channel.
    ///
    /// # Example
    /// ```ignore
    /// let cmd = Qail::listen("orders");
    /// // Generates: LISTEN orders
    /// ```
    pub fn listen(channel: impl Into<String>) -> Self {
        Self {
            action: Action::Listen,
            channel: Some(channel.into()),
            ..Default::default()
        }
    }

    /// Create an UNLISTEN command to unsubscribe from a channel.
    ///
    /// # Example
    /// ```ignore
    /// let cmd = Qail::unlisten("orders");
    /// // Generates: UNLISTEN orders
    /// ```
    pub fn unlisten(channel: impl Into<String>) -> Self {
        Self {
            action: Action::Unlisten,
            channel: Some(channel.into()),
            ..Default::default()
        }
    }

    /// Create a NOTIFY command to send a message to a channel.
    ///
    /// # Example
    /// ```ignore
    /// let cmd = Qail::notify("orders", "new_order:123");
    /// // Generates: NOTIFY orders, 'new_order:123'
    /// ```
    pub fn notify(channel: impl Into<String>, payload: impl Into<String>) -> Self {
        Self {
            action: Action::Notify,
            channel: Some(channel.into()),
            payload: Some(payload.into()),
            ..Default::default()
        }
    }

    /// Create a NOTIFY on the channel a gateway `subscribe(fragment)` under
    /// `ctx` actually listens on.
    ///
    /// The gateway derives its real PostgreSQL channel from
    /// `(scope, fragment)` via [`crate::rls::channel::scoped_channel_for`];
    /// this is the producer-side half of that contract, so application code
    /// never re-implements the naming convention.
    ///
    /// # Example
    /// ```ignore
    /// let ctx = RlsContext::tenant("acme");
    /// let cmd = Qail::notify_scoped(&ctx, "chat_42", r#"{"id":7}"#)?;
    /// // Generates: NOTIFY "t_4_acme_chat_42", '{"id":7}'
