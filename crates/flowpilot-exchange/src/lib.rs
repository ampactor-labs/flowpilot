//! Centralized exchange (CEX) adapter for flowpilot.
//!
//! This crate provides the [`CexClient`] which implements the [`Exchange`](flowpilot_core::traits::Exchange)
//! trait for connecting to Crypto.com Exchange. It handles authentication, order placement,
//! balance queries, and real-time WebSocket streams.
//!
//! # Main Types
//!
//! - [`CexClient`]: The primary exchange client implementing `Exchange`
//! - [`account`]: Account and balance management
//! - [`auth`]: HMAC-SHA256 request signing
//! - [`orderbook`]: Order book data structures
//! - [`stream`]: WebSocket price and user data streams
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_exchange::CexClient;
//! use flowpilot_core::{TradePair, traits::Exchange};
//!
//! let client = CexClient::new(&config)?;
//! let balance = client.get_balance("USDT").await?;
//! let ticker = client.get_ticker(&TradePair::new("BTC", "USDT")).await?;
//! ```

/// Account balance queries and asset tracking.
pub mod account;
/// HMAC-SHA256 request signing for CEX API authentication.
pub mod auth;
/// CEX REST and WebSocket client implementation.
pub mod client;
/// Order book data structures and snapshots.
pub mod orderbook;
/// Real-time WebSocket price and user data streams.
pub mod stream;

pub use client::CexClient;
