//! WebSocket support for real-time communication.
//!
//! This module provides WebSocket handling for bidirectional communication with clients.
//! Clients can send commands and receive real-time updates.

mod handler;
mod messages;

pub use handler::ws_handler;
pub use messages::{WsClientMessage, WsServerMessage};
