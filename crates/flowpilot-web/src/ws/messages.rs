//! WebSocket message types.

use flowpilot_api::{
    ArbOpportunityData, ArbStatusData, Command, CommandResponse, GridStatusData, LpPositionData,
    LpStatusData, RiskStatusData,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Messages sent from client to server over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    /// Ping to keep connection alive.
    Ping,

    /// Execute a command.
    Command {
        /// Optional request ID for correlation.
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The command to execute.
        command: Command,
    },

    /// Subscribe to specific event types.
    Subscribe {
        /// Event channels to subscribe to.
        channels: Vec<String>,
    },

    /// Unsubscribe from event types.
    Unsubscribe {
        /// Event channels to unsubscribe from.
        channels: Vec<String>,
    },

    /// Authenticate with a JWT token.
    Authenticate {
        /// JWT token.
        token: String,
    },
}

/// Messages sent from server to client over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsServerMessage {
    /// Pong response to ping.
    Pong,

    /// Connection established successfully.
    Connected {
        /// Server version.
        version: String,
        /// Available subscription channels.
        channels: Vec<String>,
    },

    /// Authentication result.
    Authenticated {
        /// Whether authentication succeeded.
        success: bool,
        /// Error message if failed.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    /// Subscription confirmed.
    Subscribed {
        /// Channels successfully subscribed to.
        channels: Vec<String>,
    },

    /// Unsubscription confirmed.
    Unsubscribed {
        /// Channels unsubscribed from.
        channels: Vec<String>,
    },

    /// Command response.
    CommandResponse(CommandResponse),

    /// Error message.
    Error {
        /// Error code.
        code: String,
        /// Error message.
        message: String,
        /// Related request ID if applicable.
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },

    // ─────────────────────────────────────────────────────────────────────────
    // Real-time event broadcasts
    // ─────────────────────────────────────────────────────────────────────────
    /// LP position update.
    LpPositionUpdate(LpPositionData),

    /// LP status update.
    LpStatusUpdate(LpStatusData),

    /// Grid strategy status update.
    GridStatusUpdate(GridStatusData),

    /// Arbitrage opportunity detected.
    ArbOpportunity(ArbOpportunityData),

    /// Arbitrage status update.
    ArbStatusUpdate(ArbStatusData),

    /// Risk status update.
    RiskStatusUpdate(RiskStatusData),

    /// Risk alert.
    RiskAlert {
        /// Alert message.
        message: String,
        /// Severity: "info", "warning", "critical".
        severity: String,
    },

    /// Price update.
    PriceUpdate {
        /// Trading pair symbol.
        symbol: String,
        /// Current price.
        price: Decimal,
    },

    /// Trade executed.
    TradeExecuted {
        /// Strategy that executed the trade.
        strategy: String,
        /// Trade details as JSON.
        trade: serde_json::Value,
    },
}

impl WsServerMessage {
    /// Create an error message.
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.into(),
            message: message.into(),
            request_id: None,
        }
    }

    /// Create an error message with request ID.
    pub fn error_with_request_id(
        code: impl Into<String>,
        message: impl Into<String>,
        request_id: String,
    ) -> Self {
        Self::Error {
            code: code.into(),
            message: message.into(),
            request_id: Some(request_id),
        }
    }

    /// Get the channel this message belongs to (for subscription filtering).
    pub fn channel(&self) -> Option<&'static str> {
        match self {
            Self::LpPositionUpdate(_) | Self::LpStatusUpdate(_) => Some("lp"),
            Self::GridStatusUpdate(_) => Some("grid"),
            Self::ArbOpportunity(_) | Self::ArbStatusUpdate(_) => Some("arb"),
            Self::RiskStatusUpdate(_) | Self::RiskAlert { .. } => Some("risk"),
            Self::PriceUpdate { .. } => Some("prices"),
            Self::TradeExecuted { .. } => Some("trades"),
            _ => None,
        }
    }
}

/// Available subscription channels.
pub const CHANNELS: &[&str] = &["lp", "grid", "arb", "risk", "prices", "trades"];

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_client_message_serialization() {
        let msg = WsClientMessage::Ping;
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("ping"));

        let parsed: WsClientMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(parsed, WsClientMessage::Ping));
    }

    #[test]
    fn test_client_command_message() {
        let msg = WsClientMessage::Command {
            request_id: Some("req-123".into()),
            command: Command::LpStatus,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("command"));
        assert!(json.contains("req-123"));
    }

    #[test]
    fn test_server_message_serialization() {
        let msg = WsServerMessage::Pong;
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("pong"));
    }

    #[test]
    fn test_server_error_message() {
        let msg = WsServerMessage::error("invalid_command", "Unknown command type");
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("error"));
        assert!(json.contains("invalid_command"));
    }

    #[test]
    fn test_price_update_message() {
        let msg = WsServerMessage::PriceUpdate {
            symbol: "SOL/USDC".into(),
            price: dec!(150.50),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("price_update"));
        assert!(json.contains("SOL/USDC"));
    }

    #[test]
    fn test_message_channel() {
        let msg = WsServerMessage::Pong;
        assert!(msg.channel().is_none());

        let msg = WsServerMessage::PriceUpdate {
            symbol: "SOL/USDC".into(),
            price: dec!(100),
        };
        assert_eq!(msg.channel(), Some("prices"));

        let msg = WsServerMessage::RiskAlert {
            message: "test".into(),
            severity: "warning".into(),
        };
        assert_eq!(msg.channel(), Some("risk"));
    }
}
