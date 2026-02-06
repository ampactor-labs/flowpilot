//! WebSocket connection handler.

use std::collections::HashSet;

use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::IntoResponse,
};
use futures::{SinkExt, StreamExt};
use tracing::{debug, error, info, warn};

use crate::AppState;
use crate::auth::JwtAuth;
use crate::ws::messages::CHANNELS;
use crate::ws::{WsClientMessage, WsServerMessage};

/// WebSocket upgrade handler.
pub async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// Handle a WebSocket connection.
async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();

    // Subscribe to broadcast events
    let mut broadcast_rx = state.broadcast.subscribe();

    // Track subscribed channels (empty = all channels)
    let mut subscribed_channels: HashSet<String> = HashSet::new();
    let mut authenticated = false;

    // Send connected message
    let connected_msg = WsServerMessage::Connected {
        version: env!("CARGO_PKG_VERSION").into(),
        channels: CHANNELS.iter().map(|s| (*s).into()).collect(),
    };
    if let Err(e) = send_message(&mut sender, &connected_msg).await {
        error!(error = %e, "failed to send connected message");
        return;
    }

    loop {
        tokio::select! {
            // Handle incoming client messages
            Some(msg) = receiver.next() => {
                match msg {
                    Ok(Message::Text(text)) => {
                        match serde_json::from_str::<WsClientMessage>(&text) {
                            Ok(client_msg) => {
                                let response = handle_client_message(
                                    client_msg,
                                    &state,
                                    &mut subscribed_channels,
                                    &mut authenticated,
                                ).await;

                                if let Some(resp) = response
                                    && let Err(e) = send_message(&mut sender, &resp).await
                                {
                                    error!(error = %e, "failed to send response");
                                    break;
                                }
                            }
                            Err(e) => {
                                warn!(error = %e, "invalid client message");
                                let error_msg = WsServerMessage::error("parse_error", e.to_string());
                                if send_message(&mut sender, &error_msg).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(Message::Binary(_)) => {
                        // We don't support binary messages
                        let error_msg = WsServerMessage::error("unsupported", "Binary messages not supported");
                        if send_message(&mut sender, &error_msg).await.is_err() {
                            break;
                        }
                    }
                    Ok(Message::Ping(data)) => {
                        if sender.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Ok(Message::Pong(_)) => {
                        // Ignore pong responses
                    }
                    Ok(Message::Close(_)) => {
                        info!("client closed connection");
                        break;
                    }
                    Err(e) => {
                        error!(error = %e, "websocket error");
                        break;
                    }
                }
            }

            // Handle broadcast events
            Ok(broadcast_msg) = broadcast_rx.recv() => {
                // Check if client is subscribed to this channel
                if should_send_to_client(&broadcast_msg, &subscribed_channels)
                    && let Err(e) = send_message(&mut sender, &broadcast_msg).await
                {
                    error!(error = %e, "failed to send broadcast");
                    break;
                }
            }

            else => break,
        }
    }

    debug!("websocket connection closed");
}

/// Handle a client message and return optional response.
async fn handle_client_message(
    msg: WsClientMessage,
    state: &AppState,
    subscribed_channels: &mut HashSet<String>,
    authenticated: &mut bool,
) -> Option<WsServerMessage> {
    match msg {
        WsClientMessage::Ping => Some(WsServerMessage::Pong),

        WsClientMessage::Authenticate { token } => {
            let jwt = JwtAuth::new(state.auth.clone());
            match jwt.validate_token(&token) {
                Ok(_claims) => {
                    *authenticated = true;
                    Some(WsServerMessage::Authenticated {
                        success: true,
                        error: None,
                    })
                }
                Err(e) => Some(WsServerMessage::Authenticated {
                    success: false,
                    error: Some(e.to_string()),
                }),
            }
        }

        WsClientMessage::Subscribe { channels } => {
            let valid_channels: Vec<String> = channels
                .into_iter()
                .filter(|c| CHANNELS.contains(&c.as_str()))
                .collect();

            for ch in &valid_channels {
                subscribed_channels.insert(ch.clone());
            }

            Some(WsServerMessage::Subscribed {
                channels: valid_channels,
            })
        }

        WsClientMessage::Unsubscribe { channels } => {
            for ch in &channels {
                subscribed_channels.remove(ch);
            }
            Some(WsServerMessage::Unsubscribed { channels })
        }

        WsClientMessage::Command {
            request_id: _,
            command,
        } => {
            // Execute command through the bus
            let response = state.bus.execute(command).await;

            // Wrap in command response with optional request_id
            Some(WsServerMessage::CommandResponse(response))
        }
    }
}

/// Check if a broadcast message should be sent to a client based on subscriptions.
fn should_send_to_client(msg: &WsServerMessage, subscribed_channels: &HashSet<String>) -> bool {
    // Always send system messages (connected, authenticated, etc.)
    let channel = match msg.channel() {
        Some(ch) => ch,
        None => return true,
    };

    // If no specific subscriptions, send all
    if subscribed_channels.is_empty() {
        return true;
    }

    // Check if subscribed to this channel
    subscribed_channels.contains(channel)
}

/// Send a server message over the WebSocket.
async fn send_message(
    sender: &mut futures::stream::SplitSink<WebSocket, Message>,
    msg: &WsServerMessage,
) -> Result<(), axum::Error> {
    let json = serde_json::to_string(msg).map_err(axum::Error::new)?;
    sender.send(Message::Text(json.into())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_send_to_client_no_subscriptions() {
        let channels = HashSet::new();

        let msg = WsServerMessage::Pong;
        assert!(should_send_to_client(&msg, &channels));

        let msg = WsServerMessage::PriceUpdate {
            symbol: "SOL".into(),
            price: rust_decimal_macros::dec!(100),
        };
        assert!(should_send_to_client(&msg, &channels));
    }

    #[test]
    fn test_should_send_to_client_with_subscriptions() {
        let mut channels = HashSet::new();
        channels.insert("prices".into());

        // Price updates should be sent
        let msg = WsServerMessage::PriceUpdate {
            symbol: "SOL".into(),
            price: rust_decimal_macros::dec!(100),
        };
        assert!(should_send_to_client(&msg, &channels));

        // Risk alerts should not be sent
        let msg = WsServerMessage::RiskAlert {
            message: "test".into(),
            severity: "warning".into(),
        };
        assert!(!should_send_to_client(&msg, &channels));

        // System messages always sent
        let msg = WsServerMessage::Pong;
        assert!(should_send_to_client(&msg, &channels));
    }
}
