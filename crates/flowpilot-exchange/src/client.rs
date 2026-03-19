use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use flowpilot_core::config::CexConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Exchange;
use flowpilot_core::types::*;

use crate::auth;
use crate::stream;

/// Maximum number of retries on rate-limited (429) responses.
const MAX_RETRIES: u32 = 5;
/// Initial backoff duration in milliseconds for 429 retries.
const INITIAL_BACKOFF_MS: u64 = 500;

/// CEX REST + WebSocket client.
///
/// Generic enough to work with Crypto.com or Binance-style APIs.
/// Currently targets the Crypto.com Exchange API v1.
pub struct CexClient {
    http: reqwest::Client,
    config: CexConfig,
    request_id: AtomicU64,
    /// Guards WebSocket stream creation to avoid duplicate subscriptions.
    ws_lock: Arc<Mutex<()>>,
}

impl CexClient {
    /// Create a new CEX client from configuration.
    pub fn new(config: CexConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("failed to build HTTP client");

        Self {
            http,
            config,
            request_id: AtomicU64::new(1),
            ws_lock: Arc::new(Mutex::new(())),
        }
    }

    fn next_id(&self) -> u64 {
        self.request_id.fetch_add(1, Ordering::SeqCst)
    }

    fn nonce() -> u64 {
        Utc::now().timestamp_millis() as u64
    }

    /// Send a signed private API request with rate-limit retry.
    async fn signed_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, FlowpilotError> {
        let mut backoff_ms = INITIAL_BACKOFF_MS;

        for attempt in 0..=MAX_RETRIES {
            let id = self.next_id();
            let nonce = Self::nonce();
            let params_sorted = auth::sort_params(&params);
            let sign_payload =
                auth::build_sign_payload(method, id, &self.config.api_key, &params_sorted, nonce);
            let sig = auth::sign_request(&self.config.secret_key, &sign_payload);

            let body = json!({
                "id": id,
                "method": method,
                "api_key": self.config.api_key,
                "params": params,
                "sig": sig,
                "nonce": nonce,
            });

            let url = format!("{}/{}", self.config.base_url, method);
            debug!(method, attempt, "sending signed request");

            let send_result = self.http.post(&url).json(&body).send().await;

            let resp = match send_result {
                Ok(r) => r,
                Err(e) => {
                    // Network-level error: retry same as 429/5xx.
                    if attempt == MAX_RETRIES {
                        return Err(FlowpilotError::Http(e.to_string()));
                    }
                    warn!(backoff_ms, attempt, error = %e, "network error, backing off");
                    tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                    backoff_ms *= 2;
                    continue;
                }
            };

            let status = resp.status();

            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                if attempt == MAX_RETRIES {
                    return Err(FlowpilotError::RateLimited {
                        retry_after_ms: backoff_ms,
                    });
                }
                warn!(backoff_ms, attempt, "rate limited, backing off");
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms *= 2;
                continue;
            }

            // Retry on 5xx (server-side transient errors) with the same backoff.
            if status.is_server_error() {
                if attempt == MAX_RETRIES {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(FlowpilotError::Exchange(format!(
                        "HTTP {status} after {MAX_RETRIES} retries: {text}"
                    )));
                }
                warn!(backoff_ms, attempt, status = %status, "server error, backing off");
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms *= 2;
                continue;
            }

            let text = resp
                .text()
                .await
                .map_err(|e| FlowpilotError::Http(e.to_string()))?;

            if !status.is_success() {
                return Err(FlowpilotError::Exchange(format!("HTTP {status}: {text}")));
            }

            let json: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| FlowpilotError::Serialization(e.to_string()))?;

            // Check API-level error code
            if let Some(code) = json.get("code").and_then(|c| c.as_i64())
                && code != 0
            {
                let msg = json
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error");
                return Err(FlowpilotError::Exchange(format!("API error {code}: {msg}")));
            }

            return Ok(json);
        }

        Err(FlowpilotError::RateLimited {
            retry_after_ms: backoff_ms,
        })
    }

    /// Send a public (unsigned) API request with rate-limit retry.
    async fn public_request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, FlowpilotError> {
        let mut backoff_ms = INITIAL_BACKOFF_MS;

        for attempt in 0..=MAX_RETRIES {
            let id = self.next_id();
            let body = json!({
                "id": id,
                "method": method,
                "params": params,
            });

            let url = format!("{}/{}", self.config.base_url, method);
            debug!(method, attempt, "sending public request");

            let send_result = self.http.post(&url).json(&body).send().await;

            let resp = match send_result {
                Ok(r) => r,
                Err(e) => {
                    // Network-level error: retry same as 429/5xx.
                    if attempt == MAX_RETRIES {
                        return Err(FlowpilotError::Http(e.to_string()));
                    }
                    warn!(backoff_ms, attempt, error = %e, "network error, backing off");
                    tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                    backoff_ms *= 2;
                    continue;
                }
            };

            let status = resp.status();

            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                if attempt == MAX_RETRIES {
                    return Err(FlowpilotError::RateLimited {
                        retry_after_ms: backoff_ms,
                    });
                }
                warn!(backoff_ms, attempt, "rate limited, backing off");
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms *= 2;
                continue;
            }

            // Retry on 5xx (server-side transient errors) with the same backoff.
            if status.is_server_error() {
                if attempt == MAX_RETRIES {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(FlowpilotError::Exchange(format!(
                        "HTTP {status} after {MAX_RETRIES} retries: {text}"
                    )));
                }
                warn!(backoff_ms, attempt, status = %status, "server error, backing off");
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms *= 2;
                continue;
            }

            let text = resp
                .text()
                .await
                .map_err(|e| FlowpilotError::Http(e.to_string()))?;

            if !status.is_success() {
                return Err(FlowpilotError::Exchange(format!("HTTP {status}: {text}")));
            }

            let json: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| FlowpilotError::Serialization(e.to_string()))?;

            if let Some(code) = json.get("code").and_then(|c| c.as_i64())
                && code != 0
            {
                let msg = json
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error");
                return Err(FlowpilotError::Exchange(format!("API error {code}: {msg}")));
            }

            return Ok(json);
        }

        Err(FlowpilotError::RateLimited {
            retry_after_ms: backoff_ms,
        })
    }

    /// Parse a ticker response into a `TickerPrice`.
    fn parse_ticker(
        pair: &TradePair,
        result: &serde_json::Value,
    ) -> Result<TickerPrice, FlowpilotError> {
        let data = result
            .get("result")
            .and_then(|r| r.get("data"))
            .ok_or_else(|| FlowpilotError::Exchange("missing ticker data in response".into()))?;

        // Handle both single-object and array responses
        let item = if data.is_array() {
            data.get(0)
                .ok_or_else(|| FlowpilotError::Exchange("empty ticker data array".into()))?
        } else {
            data
        };

        let bid = parse_decimal_field(item, "b").or_else(|_| parse_decimal_field(item, "bid"))?;
        let ask = parse_decimal_field(item, "k").or_else(|_| parse_decimal_field(item, "ask"))?;
        let last = parse_decimal_field(item, "a").or_else(|_| parse_decimal_field(item, "last"))?;

        Ok(TickerPrice {
            pair: pair.clone(),
            bid,
            ask,
            last,
            timestamp: Utc::now(),
        })
    }

    /// Parse an order response into an `OrderResult`.
    fn parse_order_result(result: &serde_json::Value) -> Result<OrderResult, FlowpilotError> {
        let data = result
            .get("result")
            .ok_or_else(|| FlowpilotError::Exchange("missing result in order response".into()))?;

        let order_id = data
            .get("order_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let client_order_id = data
            .get("client_oid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let status = match data.get("status").and_then(|v| v.as_str()).unwrap_or("NEW") {
            "FILLED" => OrderStatus::Filled,
            "PARTIALLY_FILLED" => OrderStatus::PartiallyFilled,
            "CANCELED" | "CANCELLED" => OrderStatus::Cancelled,
            "REJECTED" => OrderStatus::Rejected,
            _ => OrderStatus::New,
        };

        let filled_quantity =
            parse_decimal_field(data, "cumulative_quantity").unwrap_or(Decimal::ZERO);
        let filled_price = parse_decimal_field(data, "avg_price").ok();

        Ok(OrderResult {
            order_id,
            client_order_id,
            status,
            filled_quantity,
            filled_price,
        })
    }
}

fn parse_decimal_field(value: &serde_json::Value, field: &str) -> Result<Decimal, FlowpilotError> {
    let v = value
        .get(field)
        .ok_or_else(|| FlowpilotError::Exchange(format!("missing field: {field}")))?;

    if let Some(s) = v.as_str() {
        s.parse::<Decimal>()
            .map_err(|e| FlowpilotError::Exchange(format!("invalid decimal in {field}: {e}")))
    } else if let Some(n) = v.as_f64() {
        // Fallback for numeric JSON values
        Decimal::try_from(n)
            .map_err(|e| FlowpilotError::Exchange(format!("invalid decimal in {field}: {e}")))
    } else {
        Err(FlowpilotError::Exchange(format!(
            "unexpected type for {field}"
        )))
    }
}

#[async_trait]
impl Exchange for CexClient {
    async fn balance(&self, asset: &str) -> Result<Decimal, FlowpilotError> {
        let resp = self
            .signed_request("private/get-account-summary", json!({"currency": asset}))
            .await?;

        let accounts = resp
            .get("result")
            .and_then(|r| r.get("accounts"))
            .and_then(|a| a.as_array())
            .ok_or_else(|| {
                FlowpilotError::Exchange("missing accounts in balance response".into())
            })?;

        for acct in accounts {
            if acct.get("currency").and_then(|c| c.as_str()) == Some(asset) {
                return parse_decimal_field(acct, "available");
            }
        }

        Ok(Decimal::ZERO)
    }

    async fn ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError> {
        let instrument = format!("{}_{}", pair.base, pair.quote);
        let resp = self
            .public_request("public/get-ticker", json!({"instrument_name": instrument}))
            .await?;

        Self::parse_ticker(pair, &resp)
    }

    async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError> {
        let instrument = format!("{}_{}", order.pair.base, order.pair.quote);
        let side = match order.side {
            OrderSide::Buy => "BUY",
            OrderSide::Sell => "SELL",
        };
        let order_type = match order.order_type {
            OrderType::Limit => "LIMIT",
            OrderType::Market => "MARKET",
        };

        let mut params = json!({
            "instrument_name": instrument,
            "side": side,
            "type": order_type,
            "quantity": order.quantity.to_string(),
            "client_oid": order.client_order_id,
        });

        if let Some(price) = &order.price {
            params["price"] = json!(price.to_string());
        }

        let resp = self.signed_request("private/create-order", params).await?;

        Self::parse_order_result(&resp)
    }

    async fn cancel_order(&self, pair: &TradePair, order_id: &str) -> Result<(), FlowpilotError> {
        let instrument = format!("{}_{}", pair.base, pair.quote);
        self.signed_request(
            "private/cancel-order",
            json!({
                "instrument_name": instrument,
                "order_id": order_id,
            }),
        )
        .await?;
        Ok(())
    }

    async fn open_orders(&self, pair: &TradePair) -> Result<Vec<Order>, FlowpilotError> {
        let instrument = format!("{}_{}", pair.base, pair.quote);
        let resp = self
            .signed_request(
                "private/get-open-orders",
                json!({"instrument_name": instrument}),
            )
            .await?;

        let orders = resp
            .get("result")
            .and_then(|r| r.get("order_list"))
            .and_then(|o| o.as_array())
            .unwrap_or(&vec![])
            .iter()
            .filter_map(|o| parse_order(pair, o).ok())
            .collect();

        Ok(orders)
    }

    async fn subscribe_price(&self, pair: &TradePair) -> Result<PriceStream, FlowpilotError> {
        let _guard = self.ws_lock.lock().await;
        stream::subscribe_price(&self.config, pair).await
    }

    async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError> {
        let _guard = self.ws_lock.lock().await;
        stream::subscribe_user_data(&self.config).await
    }
}

fn parse_order(pair: &TradePair, v: &serde_json::Value) -> Result<Order, FlowpilotError> {
    let id = v
        .get("order_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let client_order_id = v
        .get("client_oid")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let side = match v.get("side").and_then(|s| s.as_str()).unwrap_or("BUY") {
        "SELL" => OrderSide::Sell,
        _ => OrderSide::Buy,
    };
    let order_type = match v.get("type").and_then(|t| t.as_str()).unwrap_or("LIMIT") {
        "MARKET" => OrderType::Market,
        _ => OrderType::Limit,
    };
    let price = parse_decimal_field(v, "price").unwrap_or(Decimal::ZERO);
    let quantity = parse_decimal_field(v, "quantity").unwrap_or(Decimal::ZERO);
    let filled_quantity = parse_decimal_field(v, "cumulative_quantity").unwrap_or(Decimal::ZERO);
    let status = match v.get("status").and_then(|s| s.as_str()).unwrap_or("NEW") {
        "FILLED" => OrderStatus::Filled,
        "PARTIALLY_FILLED" => OrderStatus::PartiallyFilled,
        "CANCELED" | "CANCELLED" => OrderStatus::Cancelled,
        "REJECTED" => OrderStatus::Rejected,
        _ => OrderStatus::New,
    };

    let created_ms = v
        .get("create_time")
        .and_then(|t| t.as_i64())
        .unwrap_or_else(|| Utc::now().timestamp_millis());
    let created_at = chrono::DateTime::from_timestamp_millis(created_ms).unwrap_or_else(Utc::now);

    Ok(Order {
        id,
        client_order_id,
        pair: pair.clone(),
        side,
        order_type,
        price,
        quantity,
        filled_quantity,
        status,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_parse_ticker() {
        let pair = TradePair::new("BTC", "USDT");
        let resp = json!({
            "result": {
                "data": {
                    "b": "50000.00",
                    "k": "50010.00",
                    "a": "50005.00"
                }
            }
        });
        let ticker = CexClient::parse_ticker(&pair, &resp).unwrap();
        assert_eq!(ticker.bid, dec!(50000.00));
        assert_eq!(ticker.ask, dec!(50010.00));
        assert_eq!(ticker.last, dec!(50005.00));
    }

    #[test]
    fn test_parse_ticker_array() {
        let pair = TradePair::new("ETH", "USDT");
        let resp = json!({
            "result": {
                "data": [{
                    "b": "3000.00",
                    "k": "3001.00",
                    "a": "3000.50"
                }]
            }
        });
        let ticker = CexClient::parse_ticker(&pair, &resp).unwrap();
        assert_eq!(ticker.bid, dec!(3000.00));
    }

    #[test]
    fn test_parse_order_result() {
        let resp = json!({
            "result": {
                "order_id": "12345",
                "client_oid": "my-order-1",
                "status": "NEW",
                "cumulative_quantity": "0",
                "avg_price": "0"
            }
        });
        let result = CexClient::parse_order_result(&resp).unwrap();
        assert_eq!(result.order_id, "12345");
        assert_eq!(result.status, OrderStatus::New);
        assert_eq!(result.filled_quantity, Decimal::ZERO);
    }

    #[test]
    fn test_parse_order() {
        let pair = TradePair::new("BTC", "USDT");
        let v = json!({
            "order_id": "999",
            "client_oid": "c1",
            "side": "BUY",
            "type": "LIMIT",
            "price": "50000",
            "quantity": "0.01",
            "cumulative_quantity": "0",
            "status": "NEW",
            "create_time": 1700000000000_i64
        });
        let order = parse_order(&pair, &v).unwrap();
        assert_eq!(order.id, "999");
        assert_eq!(order.side, OrderSide::Buy);
        assert_eq!(order.price, dec!(50000));
        assert_eq!(order.quantity, dec!(0.01));
    }

    #[test]
    fn test_parse_decimal_field() {
        let v = json!({"price": "123.45"});
        assert_eq!(parse_decimal_field(&v, "price").unwrap(), dec!(123.45));

        let v2 = json!({"price": 100});
        assert!(parse_decimal_field(&v2, "price").is_ok());

        let v3 = json!({"other": "1"});
        assert!(parse_decimal_field(&v3, "price").is_err());
    }
}
