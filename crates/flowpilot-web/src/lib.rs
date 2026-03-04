//! Web server for flowpilot.
//!
//! This crate provides an Axum-based HTTP server with REST endpoints and WebSocket
//! support for real-time updates. All endpoints delegate to the [`CommandBus`] from
//! flowpilot-api.
//!
//! # Architecture
//!
//! ```text
//!                      ┌─────────────────┐
//!                      │   HTTP Client   │
//!                      └────────┬────────┘
//!                               │
//!                      ┌────────▼────────┐
//!                      │  Axum Router    │
//!                      │  (/api/v1/...)  │
//!                      └────────┬────────┘
//!                               │
//!           ┌───────────────────┼───────────────────┐
//!           │                   │                   │
//!    ┌──────▼──────┐     ┌──────▼──────┐     ┌──────▼──────┐
//!    │  REST API   │     │  WebSocket  │     │    Auth     │
//!    │  handlers   │     │   handler   │     │  middleware │
//!    └──────┬──────┘     └──────┬──────┘     └─────────────┘
//!           │                   │
//!           └─────────┬─────────┘
//!                     │
//!              ┌──────▼──────┐
//!              │ CommandBus  │
//!              └─────────────┘
//! ```
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_web::{WebServer, WebServerConfig};
//! use flowpilot_api::FlowpilotCommandBus;
//!
//! let bus = FlowpilotCommandBus::new(lp, grid, arb, risk, status);
//! let config = WebServerConfig {
//!     host: "127.0.0.1".into(),
//!     port: 8080,
//!     jwt_secret: "your-secret-key".into(),
//! };
//!
//! let server = WebServer::new(config, bus);
//! server.run().await?;
//! ```

#![allow(missing_docs)]

pub mod auth;
pub mod broadcast;
pub mod error;
pub mod handlers;
pub mod router;
pub mod ws;

// Re-export main types
pub use auth::{AuthConfig, Claims, JwtAuth};
pub use broadcast::BroadcastHub;
pub use error::{WebError, WebResult};
pub use router::create_router;
pub use ws::{WsClientMessage, WsServerMessage};

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use flowpilot_api::CommandBus;
use tokio::net::TcpListener;
// use tokio::sync::broadcast; // Removed - conflicts with broadcast module
use tracing::info;

/// Configuration for the web server.
#[derive(Debug, Clone)]
pub struct WebServerConfig {
    /// Host address to bind to.
    pub host: String,
    /// Port to listen on.
    pub port: u16,
    /// JWT secret for token signing/verification.
    pub jwt_secret: String,
    /// Token expiry duration in seconds.
    pub token_expiry_secs: u64,
    /// Enable CORS for development.
    pub cors_enabled: bool,
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8080,
            jwt_secret: "change-me-in-production".into(),
            token_expiry_secs: 3600,
            cors_enabled: true,
        }
    }
}

/// Application state shared across handlers.
#[derive(Clone)]
pub struct AppState {
    /// The command bus for executing commands.
    pub bus: Arc<dyn CommandBus>,
    /// Broadcast hub for real-time events.
    pub broadcast: BroadcastHub,
    /// JWT authentication config.
    pub auth: AuthConfig,
    /// Server startup timestamp for uptime tracking.
    pub started_at: Instant,
}

/// Web server for flowpilot.
pub struct WebServer {
    config: WebServerConfig,
    state: AppState,
}

impl WebServer {
    /// Create a new web server with the given configuration and command bus.
    pub fn new<B: CommandBus + 'static>(config: WebServerConfig, bus: B) -> Self {
        let auth = AuthConfig {
            secret: config.jwt_secret.clone(),
            expiry_secs: config.token_expiry_secs,
        };
        let broadcast = BroadcastHub::new(1024);
        let state = AppState {
            bus: Arc::new(bus),
            broadcast,
            auth,
            started_at: Instant::now(),
        };
        Self { config, state }
    }

    /// Get the broadcast hub for sending events.
    pub fn broadcast(&self) -> &BroadcastHub {
        &self.state.broadcast
    }

    /// Build the Axum router.
    pub fn router(&self) -> Router {
        create_router(self.state.clone(), self.config.cors_enabled)
    }

    /// Run the web server.
    pub async fn run(self) -> std::io::Result<()> {
        let addr: SocketAddr = format!("{}:{}", self.config.host, self.config.port)
            .parse()
            .expect("valid socket address");

        let router = self.router();
        let listener = TcpListener::bind(addr).await?;

        info!("flowpilot web server listening on {}", addr);

        axum::serve(listener, router).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = WebServerConfig::default();
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.port, 8080);
        assert!(config.cors_enabled);
    }
}
