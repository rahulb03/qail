#[cfg(test)]
mod tests {
    use crate::driver::{PgError, PgServerError};

    fn server_error(code: &str, message: &str) -> PgError {
        PgError::QueryServer(PgServerError {
            severity: "ERROR".to_string(),
            code: code.to_string(),
            message: message.to_string(),
            detail: None,
            hint: None,
        })
    }

    #[test]
    fn prepared_statement_missing_is_retryable() {
        let err = server_error("26000", "prepared statement \"s1\" does not exist");
        assert!(err.is_prepared_statement_retryable());
    }

    #[test]
    fn cached_plan_replanned_is_retryable() {
        let err = server_error("0A000", "cached plan must be replanned");
        assert!(err.is_prepared_statement_retryable());
    }

    #[test]
    fn unrelated_server_error_is_not_retryable() {
        let err = server_error("23505", "duplicate key value violates unique constraint");
        assert!(!err.is_prepared_statement_retryable());
    }

    #[test]
    fn prepared_statement_already_exists_is_detected() {
        let err = server_error("42P05", "prepared statement \"s1\" already exists");
        assert!(err.is_prepared_statement_already_exists());
    }

    #[test]
    fn prepared_statement_already_exists_non_matching_code_is_not_detected() {
        let err = server_error("26000", "prepared statement \"s1\" already exists");
        assert!(!err.is_prepared_statement_already_exists());
    }

    // ══════════════════════════════════════════════════════════════════
    // is_transient_server_error
    // ══════════════════════════════════════════════════════════════════

    #[test]
    fn serialization_failure_is_transient() {
        let err = server_error("40001", "could not serialize access");
        assert!(err.is_transient_server_error());
    }

    #[test]
    fn deadlock_detected_is_transient() {
        let err = server_error("40P01", "deadlock detected");
        assert!(err.is_transient_server_error());
    }

    #[test]
    fn cannot_connect_now_is_transient() {
        let err = server_error("57P03", "the database system is starting up");
        assert!(err.is_transient_server_error());
    }

    #[test]
    fn admin_shutdown_is_transient() {
        let err = server_error(
            "57P01",
            "terminating connection due to administrator command",
        );
        assert!(err.is_transient_server_error());
    }

    #[test]
    fn connection_exception_class_is_transient() {
        let err = server_error("08006", "connection failure");
        assert!(err.is_transient_server_error());
    }

    #[test]
    fn connection_does_not_exist_is_transient() {
        let err = server_error("08003", "connection does not exist");
        assert!(err.is_transient_server_error());
    }

    #[test]
    fn unique_violation_is_not_transient() {
        let err = server_error("23505", "duplicate key value violates unique constraint");
        assert!(!err.is_transient_server_error());
    }

    #[test]
    fn syntax_error_is_not_transient() {
        let err = server_error("42601", "syntax error at or near \"SELECT\"");
        assert!(!err.is_transient_server_error());
    }

