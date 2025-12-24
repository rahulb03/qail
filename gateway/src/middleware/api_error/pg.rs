use super::{ApiError, ApiErrorData};

impl ApiError {
    /// Parse a Postgres error string and extract structured hints.
    pub fn from_pg_error(pg_err: &str, table_name: Option<&str>) -> Self {
        let lower = pg_err.to_lowercase();

        if lower.contains("unique") || lower.contains("duplicate key") || lower.contains("23505") {
            tracing::warn!(raw = %pg_err, "unique_violation");
            return Self::new(ApiErrorData {
                code: "CONFLICT".to_string(),
                message: "A record with this value already exists.".to_string(),
                details: None,
                request_id: None,
                hint: Some("Use a different value or update the existing record".to_string()),
                table: table_name.map(|s| s.to_string()),
                column: extract_column_from_constraint(pg_err),
            });
        }

        if lower.contains("foreign key") || lower.contains("23503") {
            tracing::warn!(raw = %pg_err, "fk_violation");
            return Self::new(ApiErrorData {
                code: "VALIDATION_ERROR".to_string(),
                message: "Referenced record does not exist.".to_string(),
                details: None,
                request_id: None,
                hint: Some("Ensure the referenced ID exists before inserting".to_string()),
                table: table_name.map(|s| s.to_string()),
                column: extract_column_from_constraint(pg_err),
            });
        }

        if lower.contains("not-null") || lower.contains("null value") || lower.contains("23502") {
            tracing::warn!(raw = %pg_err, "not_null_violation");
            return Self::new(ApiErrorData {
                code: "VALIDATION_ERROR".to_string(),
                message: "A required field is missing.".to_string(),
                details: None,
                request_id: None,
                hint: Some("Provide all required fields".to_string()),
                table: table_name.map(|s| s.to_string()),
                column: extract_column_from_pg_null_error(pg_err),
            });
        }

        if lower.contains("row-level security") || lower.contains("new row violates") {
            tracing::warn!(raw = %pg_err, "rls_violation");
            return Self::new(ApiErrorData {
                code: "FORBIDDEN".to_string(),
                message: "Access denied by row-level security policy.".to_string(),
                details: None,
                request_id: None,
                hint: Some("Your session does not have permission for this operation".to_string()),
                table: table_name.map(|s| s.to_string()),
                column: None,
            });
        }

        Self::query_error(pg_err)
    }

    /// Map a `qail-pg` driver error into stable API semantics.
    pub fn from_pg_driver_error(err: &qail_pg::PgError, table_name: Option<&str>) -> Self {
        if let Some(server) = err.server_error() {
            return Self::from_pg_server_error(server, table_name);
        }

        match err {
            qail_pg::PgError::Query(msg) => Self::from_pg_error(msg, table_name),
            qail_pg::PgError::Timeout(_) => Self::timeout(),
            qail_pg::PgError::Auth(msg) => {
                tracing::warn!(detail = %msg, "pg_auth_error");
                Self::forbidden("Database authentication failed.")
            }
            qail_pg::PgError::Connection(_)
            | qail_pg::PgError::Io(_)
            | qail_pg::PgError::PoolClosed
            | qail_pg::PgError::PoolExhausted { .. } => Self::connection_error(err.to_string()),
            _ => Self::query_error(err.to_string()),
        }
    }

    fn from_pg_server_error(server: &qail_pg::PgServerError, table_name: Option<&str>) -> Self {
        let sqlstate = server.code.as_str();
        let class = if sqlstate.len() >= 2 {
            &sqlstate[..2]
        } else {
            "??"
        };
        crate::metrics::record_db_error(sqlstate, class);

        match sqlstate {
            "23505" => {
                tracing::warn!(sqlstate = %sqlstate, message = %server.message, "pg_unique_violation");
                Self::new(ApiErrorData {
                    code: "CONFLICT".to_string(),
                    message: "A record with this value already exists.".to_string(),
                    details: None,
                    request_id: None,
                    hint: Some("Use a different value or update the existing record".to_string()),
                    table: table_name.map(|s| s.to_string()),
                    column: extract_column_from_constraint(&server.message),
                })
            }
            "23503" | "23502" | "23514" => {
