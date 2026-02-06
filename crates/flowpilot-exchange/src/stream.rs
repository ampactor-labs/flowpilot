use chrono::Utc;
use futures::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};

use flowpilot_core::config::CexConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::types::*;

use crate::auth;

/// Channel buffer size for price and user data streams.
const CHANNEL_BUFFER: usize = 256;
/// Maximum number of consecutive reconnection attempts before giving up.
const MAX_RECONNECT_ATTEMPTS: u32 = 10;
/// Base delay between reconnection attempts (doubles each attempt).
const RECONNECT_BASE_DELAY_MS: u64 = 1000;

/// Subscribe to real-time price updates for a trading pair.
///
/// Spawns a background task that maintains a WebSocket connection,
/// handles reconnection on disconnect, and forwards price ticks
/// through the returned channel.
pub async fn subscribe_price(
    config: &CexConfig,
    pair: &TradePair,
) -> Result<PriceStream, FlowpilotError> {
    let (tx, rx) = mpsc::channel(CHANNEL_BUFFER);
    let ws_url = config.ws_url.clone();
    let instrument = format!("{}_{}", pair.base, pair.quote);
    let pair = pair.clone();

    tokio::spawn(async move {
        let mut reconnect_attempts = 0u32;

        loop {
            match connect_and_subscribe_price(&ws_url, &instrument, &pair, &tx).await {
                Ok(()) => {
                    info!(instrument, "price stream ended normally");
                    break;
                }
                Err(e) => {
                    reconnect_attempts += 1;
                    if reconnect_attempts > MAX_RECONNECT_ATTEMPTS {
                        error!(
                            instrument,
                            attempts = reconnect_attempts,
                            "max reconnect attempts reached, giving up"
                        );
                        break;
                    }
                    let delay =
                        RECONNECT_BASE_DELAY_MS * 2u64.saturating_pow(reconnect_attempts - 1);
                    warn!(
                        instrument,
                        error = %e,
                        attempt = reconnect_attempts,
                        delay_ms = delay,
                        "price stream disconnected, reconnecting"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
            }
        }
    });

    Ok(rx)
}

async fn connect_and_subscribe_price(
    ws_url: &str,
    instrument: &str,
    pair: &TradePair,
    tx: &mpsc::Sender<TickerPrice>,
) -> Result<(), FlowpilotError> {
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

    let sub_msg = json!({
        "id": 1,
        "method": "subscribe",
        "params": {
            "channels": [format!("ticker.{instrument}")]
        }
    });

    ws.send(Message::Text(sub_msg.to_string().into()))
        .await
        .map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

    debug!(instrument, "subscribed to price stream");

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

        match msg {
            Message::Text(text) => {
                if let Some(ticker) = parse_price_message(&text, pair)
                    && tx.send(ticker).await.is_err()
                {
                    debug!("price stream receiver dropped, stopping");
                    break;
                }
            }
            Message::Ping(data) => {
                let _ = ws.send(Message::Pong(data)).await;
            }
            Message::Close(_) => {
                info!(instrument, "price stream server sent close");
                return Err(FlowpilotError::WebSocket("server closed connection".into()));
            }
            _ => {}
        }
    }

    Ok(())
}

fn parse_price_message(text: &str, pair: &TradePair) -> Option<TickerPrice> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;

    // Check if this is a ticker data message
    let method = v.get("method")?.as_str()?;
    if method != "subscribe" {
        return None;
    }

    let result = v.get("result")?;
    let channel = result.get("channel")?.as_str()?;
    if !channel.starts_with("ticker.") {
        return None;
    }

    let data = result.get("data")?;
    // Handle both single object and array
    let item = if data.is_array() { data.get(0)? } else { data };

    let bid = item
        .get("b")
        .or_else(|| item.get("bid"))
        .and_then(parse_decimal_value)?;
    let ask = item
        .get("k")
        .or_else(|| item.get("ask"))
        .and_then(parse_decimal_value)?;
    let last = item
        .get("a")
        .or_else(|| item.get("last"))
        .and_then(parse_decimal_value)?;

    Some(TickerPrice {
        pair: pair.clone(),
        bid,
        ask,
        last,
        timestamp: Utc::now(),
    })
}

/// Subscribe to the user data stream (order fills, balance updates).
///
/// Requires authentication. Spawns a background task with reconnection.
pub async fn subscribe_user_data(config: &CexConfig) -> Result<UserDataStream, FlowpilotError> {
    let (tx, rx) = mpsc::channel(CHANNEL_BUFFER);
    let ws_url = config.ws_url.clone();
    let api_key = config.api_key.clone();
    let secret_key = config.secret_key.clone();

    tokio::spawn(async move {
        let mut reconnect_attempts = 0u32;

        loop {
            match connect_and_subscribe_user_data(&ws_url, &api_key, &secret_key, &tx).await {
                Ok(()) => {
                    info!("user data stream ended normally");
                    break;
                }
                Err(e) => {
                    reconnect_attempts += 1;
                    if reconnect_attempts > MAX_RECONNECT_ATTEMPTS {
                        error!(
                            attempts = reconnect_attempts,
                            "max reconnect attempts reached for user data stream"
                        );
                        break;
                    }
                    let delay =
                        RECONNECT_BASE_DELAY_MS * 2u64.saturating_pow(reconnect_attempts - 1);
                    warn!(
                        error = %e,
                        attempt = reconnect_attempts,
                        delay_ms = delay,
                        "user data stream disconnected, reconnecting"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
            }
        }
    });

    Ok(rx)
}

async fn connect_and_subscribe_user_data(
    ws_url: &str,
    api_key: &str,
    secret_key: &str,
    tx: &mpsc::Sender<UserDataEvent>,
) -> Result<(), FlowpilotError> {
    // User data streams typically use a separate endpoint
    let user_ws_url = ws_url.replace("/market", "/user");

    let (mut ws, _) = tokio_tungstenite::connect_async(&user_ws_url)
        .await
        .map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

    // Authenticate
    let nonce = Utc::now().timestamp_millis() as u64;
    let id = 1u64;
    let sign_payload = auth::build_sign_payload("public/auth", id, api_key, "", nonce);
    let sig = auth::sign_request(secret_key, &sign_payload);

    let auth_msg = json!({
        "id": id,
        "method": "public/auth",
        "api_key": api_key,
        "sig": sig,
        "nonce": nonce,
    });

    ws.send(Message::Text(auth_msg.to_string().into()))
        .await
        .map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

    // Subscribe to user order and balance channels
    let sub_msg = json!({
        "id": 2,
        "method": "subscribe",
        "params": {
            "channels": ["user.order", "user.balance"]
        }
    });

    ws.send(Message::Text(sub_msg.to_string().into()))
        .await
        .map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

    debug!("subscribed to user data stream");

    while let Some(msg) = ws.next().await {
        let msg = msg.map_err(|e| FlowpilotError::WebSocket(e.to_string()))?;

        match msg {
            Message::Text(text) => {
                for event in parse_user_data_message(&text) {
                    if tx.send(event).await.is_err() {
                        debug!("user data receiver dropped, stopping");
                        return Ok(());
                    }
                }
            }
            Message::Ping(data) => {
                let _ = ws.send(Message::Pong(data)).await;
            }
            Message::Close(_) => {
                return Err(FlowpilotError::WebSocket(
                    "user data stream closed by server".into(),
                ));
            }
            _ => {}
        }
    }

    Ok(())
}

fn parse_user_data_message(text: &str) -> Vec<UserDataEvent> {
    let mut events = Vec::new();

    let v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return events,
    };

    let method = match v.get("method").and_then(|m| m.as_str()) {
        Some(m) => m,
        None => return events,
    };

    if method != "subscribe" {
        return events;
    }

    let result = match v.get("result") {
        Some(r) => r,
        None => return events,
    };

    let channel = match result.get("channel").and_then(|c| c.as_str()) {
        Some(c) => c,
        None => return events,
    };

    let data = match result.get("data") {
        Some(d) => d,
        None => return events,
    };

    let items: Vec<&serde_json::Value> = if data.is_array() {
        data.as_array()
            .expect("is_array() checked above")
            .iter()
            .collect()
    } else {
        vec![data]
    };

    for item in items {
        match channel {
            "user.order" => {
                if let Some(event) = parse_order_update(item) {
                    events.push(event);
                }
            }
            "user.balance" => {
                if let Some(event) = parse_balance_update(item) {
                    events.push(event);
                }
            }
            _ => {}
        }
    }

    events
}

fn parse_order_update(item: &serde_json::Value) -> Option<UserDataEvent> {
    let instrument = item.get("instrument_name")?.as_str()?;
    let parts: Vec<&str> = instrument.split('_').collect();
    let (base, quote) = if parts.len() == 2 {
        (parts[0].to_string(), parts[1].to_string())
    } else {
        return None;
    };

    let id = item.get("order_id")?.as_str()?.to_string();
    let client_order_id = item
        .get("client_oid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let side = match item.get("side")?.as_str()? {
        "SELL" => OrderSide::Sell,
        _ => OrderSide::Buy,
    };

    let order_type = match item.get("type").and_then(|t| t.as_str()).unwrap_or("LIMIT") {
        "MARKET" => OrderType::Market,
        _ => OrderType::Limit,
    };

    let price = parse_decimal_value(item.get("price")?)?;
    let quantity = parse_decimal_value(item.get("quantity")?)?;
    let filled_quantity = parse_decimal_value(item.get("cumulative_quantity")?)?;

    let status = match item.get("status")?.as_str()? {
        "FILLED" => OrderStatus::Filled,
        "PARTIALLY_FILLED" => OrderStatus::PartiallyFilled,
        "CANCELED" | "CANCELLED" => OrderStatus::Cancelled,
        "REJECTED" => OrderStatus::Rejected,
        _ => OrderStatus::New,
    };

    let created_ms = item
        .get("create_time")
        .and_then(|t| t.as_i64())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let created_at = chrono::DateTime::from_timestamp_millis(created_ms).unwrap_or_else(Utc::now);

    Some(UserDataEvent::OrderUpdate(Order {
        id,
        client_order_id,
        pair: TradePair::new(base, quote),
        side,
        order_type,
        price,
        quantity,
        filled_quantity,
        status,
        created_at,
    }))
}

fn parse_balance_update(item: &serde_json::Value) -> Option<UserDataEvent> {
    let asset = item.get("currency")?.as_str()?.to_string();
    let free = parse_decimal_value(item.get("available")?)?;
    let locked = parse_decimal_value(item.get("order")?).unwrap_or(Decimal::ZERO);

    Some(UserDataEvent::BalanceUpdate {
        asset,
        free,
        locked,
    })
}

fn parse_decimal_value(v: &serde_json::Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        s.parse::<Decimal>().ok()
    } else if let Some(n) = v.as_f64() {
        Decimal::try_from(n).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_price_message_valid() {
        let pair = TradePair::new("BTC", "USDT");
        let msg = r#"{
            "method": "subscribe",
            "result": {
                "channel": "ticker.BTC_USDT",
                "data": {
                    "b": "50000.00",
                    "k": "50010.00",
                    "a": "50005.00"
                }
            }
        }"#;

        let ticker = parse_price_message(msg, &pair).unwrap();
        assert_eq!(ticker.bid, Decimal::new(5000000, 2));
        assert_eq!(ticker.ask, Decimal::new(5001000, 2));
    }

    #[test]
    fn test_parse_price_message_non_ticker() {
        let pair = TradePair::new("BTC", "USDT");
        let msg = r#"{"method": "subscribe", "result": {"channel": "heartbeat"}}"#;
        assert!(parse_price_message(msg, &pair).is_none());
    }

    #[test]
    fn test_parse_price_message_invalid_json() {
        let pair = TradePair::new("BTC", "USDT");
        assert!(parse_price_message("not json", &pair).is_none());
    }

    #[test]
    fn test_parse_user_data_order_update() {
        let msg = r#"{
            "method": "subscribe",
            "result": {
                "channel": "user.order",
                "data": [{
                    "instrument_name": "BTC_USDT",
                    "order_id": "123",
                    "client_oid": "c1",
                    "side": "BUY",
                    "type": "LIMIT",
                    "price": "50000",
                    "quantity": "0.01",
                    "cumulative_quantity": "0.01",
                    "status": "FILLED",
                    "create_time": 1700000000000
                }]
            }
        }"#;

        let events = parse_user_data_message(msg);
        assert_eq!(events.len(), 1);
        match &events[0] {
            UserDataEvent::OrderUpdate(order) => {
                assert_eq!(order.id, "123");
                assert_eq!(order.status, OrderStatus::Filled);
                assert_eq!(order.side, OrderSide::Buy);
            }
            _ => panic!("expected OrderUpdate"),
        }
    }

    #[test]
    fn test_parse_user_data_balance_update() {
        let msg = r#"{
            "method": "subscribe",
            "result": {
                "channel": "user.balance",
                "data": [{
                    "currency": "USDT",
                    "available": "1000.50",
                    "order": "200.00"
                }]
            }
        }"#;

        let events = parse_user_data_message(msg);
        assert_eq!(events.len(), 1);
        match &events[0] {
            UserDataEvent::BalanceUpdate {
                asset,
                free,
                locked,
            } => {
                assert_eq!(asset, "USDT");
                assert_eq!(*free, Decimal::new(100050, 2));
                assert_eq!(*locked, Decimal::new(20000, 2));
            }
            _ => panic!("expected BalanceUpdate"),
        }
    }

    #[test]
    fn test_parse_user_data_unrelated_method() {
        let msg = r#"{"method": "public/heartbeat", "id": 1}"#;
        let events = parse_user_data_message(msg);
        assert!(events.is_empty());
    }

    #[test]
    fn test_parse_decimal_value_string() {
        let v = serde_json::json!("123.45");
        assert_eq!(parse_decimal_value(&v), Some(Decimal::new(12345, 2)));
    }

    #[test]
    fn test_parse_decimal_value_number() {
        let v = serde_json::json!(100);
        assert!(parse_decimal_value(&v).is_some());
    }

    #[test]
    fn test_parse_decimal_value_null() {
        let v = serde_json::json!(null);
        assert!(parse_decimal_value(&v).is_none());
    }
}
