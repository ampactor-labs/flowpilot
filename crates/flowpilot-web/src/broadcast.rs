//! Broadcast hub for real-time event distribution.
//!
//! The [`BroadcastHub`] allows publishing events to all connected WebSocket clients.
//! Events are sent through a tokio broadcast channel.

use tokio::sync::broadcast;
use tracing::debug;

use crate::ws::WsServerMessage;

/// Hub for broadcasting events to all WebSocket clients.
#[derive(Clone)]
pub struct BroadcastHub {
    sender: broadcast::Sender<WsServerMessage>,
}

impl BroadcastHub {
    /// Create a new broadcast hub with the given channel capacity.
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity);
        Self { sender }
    }

    /// Subscribe to receive broadcast messages.
    ///
    /// Returns a receiver that will get all messages sent after subscription.
    pub fn subscribe(&self) -> broadcast::Receiver<WsServerMessage> {
        self.sender.subscribe()
    }

    /// Send a message to all subscribers.
    ///
    /// Returns the number of receivers that got the message.
    pub fn send(&self, msg: WsServerMessage) -> usize {
        match self.sender.send(msg) {
            Ok(count) => {
                debug!(receivers = count, "broadcast message sent");
                count
            }
            Err(_) => {
                // No receivers - this is fine, just means no clients connected
                0
            }
        }
    }

    /// Get the current number of subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.sender.receiver_count()
    }

    // Convenience methods for common event types

    /// Broadcast a command response.
    pub fn send_response(&self, response: flowpilot_api::CommandResponse) {
        self.send(WsServerMessage::CommandResponse(response));
    }

    /// Broadcast an LP position update.
    pub fn send_lp_update(&self, data: flowpilot_api::LpPositionData) {
        self.send(WsServerMessage::LpPositionUpdate(data));
    }

    /// Broadcast a grid status update.
    pub fn send_grid_update(&self, data: flowpilot_api::GridStatusData) {
        self.send(WsServerMessage::GridStatusUpdate(data));
    }

    /// Broadcast an arb opportunity.
    pub fn send_arb_opportunity(&self, data: flowpilot_api::ArbOpportunityData) {
        self.send(WsServerMessage::ArbOpportunity(data));
    }

    /// Broadcast a risk alert.
    pub fn send_risk_alert(&self, message: String, severity: String) {
        self.send(WsServerMessage::RiskAlert { message, severity });
    }

    /// Broadcast a price update.
    pub fn send_price_update(&self, symbol: String, price: rust_decimal::Decimal) {
        self.send(WsServerMessage::PriceUpdate { symbol, price });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_broadcast_no_subscribers() {
        let hub = BroadcastHub::new(16);
        let count = hub.send(WsServerMessage::Pong);
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn test_broadcast_with_subscriber() {
        let hub = BroadcastHub::new(16);
        let mut rx = hub.subscribe();

        let count = hub.send(WsServerMessage::Pong);
        assert_eq!(count, 1);

        let msg = rx.recv().await.unwrap();
        assert!(matches!(msg, WsServerMessage::Pong));
    }

    #[tokio::test]
    async fn test_multiple_subscribers() {
        let hub = BroadcastHub::new(16);
        let mut rx1 = hub.subscribe();
        let mut rx2 = hub.subscribe();

        let count = hub.send(WsServerMessage::Pong);
        assert_eq!(count, 2);

        let msg1 = rx1.recv().await.unwrap();
        let msg2 = rx2.recv().await.unwrap();
        assert!(matches!(msg1, WsServerMessage::Pong));
        assert!(matches!(msg2, WsServerMessage::Pong));
    }

    #[test]
    fn test_subscriber_count() {
        let hub = BroadcastHub::new(16);
        assert_eq!(hub.subscriber_count(), 0);

        let _rx1 = hub.subscribe();
        assert_eq!(hub.subscriber_count(), 1);

        let _rx2 = hub.subscribe();
        assert_eq!(hub.subscriber_count(), 2);
    }
}
