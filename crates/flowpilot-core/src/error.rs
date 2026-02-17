//! Error types for the flowpilot trading platform.
//!
//! All library crates use [`FlowpilotError`] for error handling. The binary crate
//! uses `anyhow` to wrap these errors with additional context.

use thiserror::Error;

/// The central error type used throughout flowpilot library crates.
///
/// Variants are grouped by subsystem (exchange, risk, Solana, etc.).
#[derive(Error, Debug)]
pub enum FlowpilotError {
    // Exchange errors
    /// Error originating from exchange adapter.
    #[error("exchange error: {0}")]
    Exchange(String),

    /// Order rejected by exchange.
    #[error("order rejected: {0}")]
    OrderRejected(String),

    /// Insufficient account balance for operation.
    #[error("insufficient balance: need {needed} {asset}, have {available}")]
    InsufficientBalance {
        /// Asset symbol.
        asset: String,
        /// Amount needed.
        needed: rust_decimal::Decimal,
        /// Amount available.
        available: rust_decimal::Decimal,
    },

    /// Exchange is rate-limiting; retry after delay.
    #[error("rate limited, retry after {retry_after_ms}ms")]
    RateLimited {
        /// Milliseconds to wait before retrying.
        retry_after_ms: u64,
    },

    // Risk errors
    /// Risk management check prevented operation.
    #[error("risk check failed: {0}")]
    RiskViolation(String),

    /// Circuit breaker activated due to risk violations.
    #[error("circuit breaker activated: {0}")]
    CircuitBreaker(String),

    /// Portfolio drawdown exceeded maximum limit.
    #[error("max drawdown exceeded: {current_pct}% > {limit_pct}%")]
    MaxDrawdownExceeded {
        /// Current drawdown percentage.
        current_pct: rust_decimal::Decimal,
        /// Maximum allowed drawdown percentage.
        limit_pct: rust_decimal::Decimal,
    },

    // Solana errors
    /// Solana RPC endpoint error.
    #[error("solana rpc error: {0}")]
    SolanaRpc(String),

    /// Solana transaction execution failed.
    #[error("transaction failed: {0}")]
    TransactionFailed(String),

    /// Jito bundle submission rejected.
    #[error("jito bundle rejected: {0}")]
    JitoBundleRejected(String),

    // Strategy errors
    /// Strategy execution error.
    #[error("strategy error: {0}")]
    Strategy(String),

    /// No arbitrage opportunity found.
    #[error("no arbitrage opportunity found")]
    NoOpportunity,

    /// Current price outside grid trading range.
    #[error("price outside grid range")]
    PriceOutsideGrid,

    // Config errors
    /// Configuration parsing or validation error.
    #[error("config error: {0}")]
    Config(String),

    /// Required environment variable not found.
    #[error("missing environment variable: {0}")]
    MissingEnvVar(String),

    // Notification errors
    /// Notification delivery failed.
    #[error("notification error: {0}")]
    Notification(String),

    // Database errors
    /// Database operation error.
    #[error("database error: {0}")]
    Database(String),

    // Network errors
    /// WebSocket connection error.
    #[error("websocket error: {0}")]
    WebSocket(String),

    /// HTTP request error.
    #[error("http error: {0}")]
    Http(String),

    // Serialization
    /// Serialization/deserialization error.
    #[error("serialization error: {0}")]
    Serialization(String),
}

impl From<serde_json::Error> for FlowpilotError {
    fn from(e: serde_json::Error) -> Self {
        FlowpilotError::Serialization(e.to_string())
    }
}

impl From<toml::de::Error> for FlowpilotError {
    fn from(e: toml::de::Error) -> Self {
        FlowpilotError::Config(e.to_string())
    }
}
