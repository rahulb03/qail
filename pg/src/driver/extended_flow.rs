//! Extended Query protocol phase tracker.
//!
//! Validates backend message ordering for Parse/Bind/Execute/Sync flows.
//! This hardens against adversarial or malformed backend sequences that
//! could otherwise be accepted by broad response loops.

use super::{PgError, PgResult};
use crate::protocol::{BackendMessage, TransactionStatus};

/// Configuration for extended-protocol response ordering.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExtendedFlowConfig {
    /// Whether a ParseComplete is expected before BindComplete on success.
    pub expect_parse_complete: bool,
    /// Whether ParameterDescription is allowed in this flow.
    pub allow_parameter_description: bool,
    /// Whether RowDescription may appear before BindComplete.
    pub allow_row_description_before_bind: bool,
    /// Whether NoData may appear before BindComplete.
    pub allow_no_data_before_bind: bool,
    /// Whether NoData may appear after BindComplete.
    pub allow_no_data_after_bind: bool,
    /// Whether successful completion must include BindComplete.
    pub require_bind_complete_on_success: bool,
    /// Whether successful completion must include a terminal completion message.
    pub require_completion_on_success: bool,
}

impl ExtendedFlowConfig {
    /// Parse + Bind + Execute + Sync (no Describe roundtrip).
    pub(crate) fn parse_bind_execute(expect_parse_complete: bool) -> Self {
        Self {
            expect_parse_complete,
            allow_parameter_description: false,
            allow_row_description_before_bind: false,
            allow_no_data_before_bind: false,
            allow_no_data_after_bind: false,
            require_bind_complete_on_success: true,
            require_completion_on_success: true,
        }
    }

    /// Parse + Bind + Describe(Portal) + Execute + Sync.
    pub(crate) fn parse_bind_describe_portal_execute() -> Self {
        Self {
            expect_parse_complete: true,
            allow_parameter_description: false,
            allow_row_description_before_bind: false,
            allow_no_data_before_bind: false,
            allow_no_data_after_bind: true,
            require_bind_complete_on_success: true,
            require_completion_on_success: true,
        }
    }

    /// Parse + Bind + Describe(Portal) + Sync.
    pub(crate) fn parse_bind_describe_portal() -> Self {
        Self {
            expect_parse_complete: true,
            allow_parameter_description: false,
            allow_row_description_before_bind: false,
            allow_no_data_before_bind: false,
            allow_no_data_after_bind: true,
            require_bind_complete_on_success: true,
            require_completion_on_success: false,
        }
    }

    /// Parse + Describe(Statement) + Bind + Execute + Sync.
    pub(crate) fn parse_describe_statement_bind_execute(expect_parse_complete: bool) -> Self {
        Self {
            expect_parse_complete,
            allow_parameter_description: true,
            allow_row_description_before_bind: true,
            allow_no_data_before_bind: true,
            allow_no_data_after_bind: false,
            require_bind_complete_on_success: true,
            require_completion_on_success: true,
        }
    }
}

/// Runtime tracker for one extended-protocol response flow.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExtendedFlowTracker {
    cfg: ExtendedFlowConfig,
    saw_parse_complete: bool,
    saw_bind_complete: bool,
    saw_completion: bool,
    saw_error_response: bool,
}

impl ExtendedFlowTracker {
    pub(crate) fn new(cfg: ExtendedFlowConfig) -> Self {
        Self {
            cfg,
            saw_parse_complete: false,
            saw_bind_complete: false,
            saw_completion: false,
            saw_error_response: false,
        }
    }

    pub(crate) fn saw_parse_complete(&self) -> bool {
        self.saw_parse_complete
    }

    /// Validate that `msg` is legal for the current flow phase.
    ///
    /// `error_pending` should be `true` when the caller has already seen an
    /// ErrorResponse in the current flow and is draining to ReadyForQuery.
    pub(crate) fn validate(
        &mut self,
        msg: &BackendMessage,
        context: &'static str,
        error_pending: bool,
    ) -> PgResult<()> {
        use BackendMessage::*;

        match msg {
            ErrorResponse(_) => {
                self.saw_error_response = true;
                return Ok(());
            }
            ParseComplete => {
                if !self.cfg.expect_parse_complete {
                    return Err(violation(
                        context,
                        "unexpected ParseComplete (Parse was not sent)",
                    ));
                }
                if self.saw_parse_complete {
