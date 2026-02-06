//! Error types for the flowpilot API layer.
//!
//! All API operations return [`ApiError`] which wraps underlying errors from
//! various subsystems (LP, Grid, Arb, Risk) and adds API-specific error variants.

use thiserror::Error;

/// Errors that can occur during API command execution.
#[derive(Error, Debug)]
pub enum ApiError {
    /// The requested resource was not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// The command parameters are invalid.
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),

    /// The operation is not allowed in the current state.
    #[error("operation not allowed: {0}")]
    NotAllowed(String),

    /// An LP operation failed.
    #[error("LP error: {0}")]
    Lp(String),

    /// A grid operation failed.
    #[error("grid error: {0}")]
    Grid(String),

    /// An arbitrage operation failed.
    #[error("arb error: {0}")]
    Arb(String),

    /// A risk check failed.
    #[error("risk error: {0}")]
    Risk(String),

    /// The command is not supported.
    #[error("unsupported command: {0}")]
    UnsupportedCommand(String),

    /// An internal error occurred.
    #[error("internal error: {0}")]
    Internal(String),

    /// Error from the core library.
    #[error("core error: {0}")]
    Core(#[from] flowpilot_core::error::FlowpilotError),
}

/// Result type alias for API operations.
pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = ApiError::NotFound("position xyz".into());
        assert_eq!(err.to_string(), "not found: position xyz");

        let err = ApiError::InvalidParameter("price must be positive".into());
        assert_eq!(err.to_string(), "invalid parameter: price must be positive");
    }

    #[test]
    fn test_from_flowpilot_error() {
        let core_err = flowpilot_core::error::FlowpilotError::Strategy("test".into());
        let api_err: ApiError = core_err.into();
        assert!(matches!(api_err, ApiError::Core(_)));
    }
}
