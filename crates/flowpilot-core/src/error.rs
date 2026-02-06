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
    #[error("exchange error: {0}")]
    Exchange(String),

    #[error("order rejected: {0}")]
    OrderRejected(String),

    #[error("insufficient balance: need {needed} {asset}, have {available}")]
    InsufficientBalance {
        asset: String,
        needed: rust_decimal::Decimal,
        available: rust_decimal::Decimal,
    },

    #[error("rate limited, retry after {retry_after_ms}ms")]
    RateLimited { retry_after_ms: u64 },

    // Risk errors
    #[error("risk check failed: {0}")]
    RiskViolation(String),

    #[error("circuit breaker activated: {0}")]
    CircuitBreaker(String),

    #[error("max drawdown exceeded: {current_pct}% > {limit_pct}%")]
    MaxDrawdownExceeded {
        current_pct: rust_decimal::Decimal,
        limit_pct: rust_decimal::Decimal,
    },

    // Solana errors
    #[error("solana rpc error: {0}")]
    SolanaRpc(String),

    #[error("transaction failed: {0}")]
    TransactionFailed(String),

    #[error("jito bundle rejected: {0}")]
    JitoBundleRejected(String),

    // Strategy errors
    #[error("strategy error: {0}")]
    Strategy(String),

    #[error("no arbitrage opportunity found")]
    NoOpportunity,

    #[error("price outside grid range")]
    PriceOutsideGrid,

    // Config errors
    #[error("config error: {0}")]
    Config(String),

    #[error("missing environment variable: {0}")]
    MissingEnvVar(String),

    // Notification errors
    #[error("notification error: {0}")]
    Notification(String),

    // Database errors
    #[error("database error: {0}")]
    Database(String),

    // Network errors
    #[error("websocket error: {0}")]
    WebSocket(String),

    #[error("http error: {0}")]
    Http(String),

    // Serialization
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
