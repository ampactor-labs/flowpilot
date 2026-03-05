//! PumpPortal WebSocket stream for real-time graduated token alerts.
//!
//! Connects to `wss://pumpportal.fun/api/data` and subscribes to migration
//! events. When a token graduates from pump.fun's bonding curve to a DEX,
//! we receive its mint address in real-time (sub-second latency).

use std::collections::HashSet;
use std::time::Duration;

use futures::stream::StreamExt;
use tokio::sync::mpsc;
use tracing::{info, warn};

const WS_URL: &str = "wss://pumpportal.fun/api/data";
const SUBSCRIBE_MSG: &str = r#"{"method":"subscribeMigration"}"#;
const MAX_BACKOFF_SECS: u64 = 30;
const DEDUP_WINDOW_SECS: i64 = 600; // 10 minutes

/// A graduated token event from PumpPortal.
#[derive(Debug, Clone)]
pub struct GraduatedToken {
    /// Token mint address (base58).
    pub mint: String,
    /// Unix timestamp when we received the event.
    pub received_at: i64,
}

/// Spawn a background task that streams graduated tokens from PumpPortal.
/// Returns an `mpsc::Receiver` that the strategy drains on each scan cycle.
pub fn spawn_stream() -> mpsc::Receiver<GraduatedToken> {
    let (tx, rx) = mpsc::channel::<GraduatedToken>(100);

    tokio::spawn(async move {
        let mut backoff_secs = 1u64;
        let mut seen: Vec<(String, i64)> = Vec::new();

        loop {
            match connect_and_stream(&tx, &mut seen).await {
                Ok(()) => {
                    info!("pumpfun stream: connection closed cleanly, reconnecting...");
                    backoff_secs = 1;
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        backoff_secs,
                        "pumpfun stream: connection error, reconnecting"
                    );
                    backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
                }
            }

            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        }
    });

    rx
}

/// PumpPortal migration event JSON structure.
#[derive(Debug, serde::Deserialize)]
struct MigrationEvent {
    /// Token mint address.
    #[serde(default)]
    mint: Option<String>,
    /// Sometimes the field is called "tokenMint".
    #[serde(default, rename = "tokenMint")]
    token_mint: Option<String>,
}

impl MigrationEvent {
    fn get_mint(&self) -> Option<&str> {
        self.mint
            .as_deref()
            .or(self.token_mint.as_deref())
            .filter(|s| !s.is_empty())
    }
}

/// Connect to PumpPortal WebSocket and stream events until disconnect.
async fn connect_and_stream(
    tx: &mpsc::Sender<GraduatedToken>,
    seen: &mut Vec<(String, i64)>,
) -> anyhow::Result<()> {
    use tokio_tungstenite::tungstenite::Message;

    info!("pumpfun stream: connecting to {WS_URL}");

    let (ws_stream, _response) = tokio_tungstenite::connect_async(WS_URL).await?;
    let (mut write, mut read) = ws_stream.split();

    // Subscribe to migration events
    use futures::sink::SinkExt;
    write.send(Message::Text(SUBSCRIBE_MSG.into())).await?;
    info!("pumpfun stream: subscribed to migrations");

    // Prune dedup window
    let now = chrono::Utc::now().timestamp();
    seen.retain(|(_, ts)| now - ts < DEDUP_WINDOW_SECS);

    let mut seen_set: HashSet<String> = seen.iter().map(|(m, _)| m.clone()).collect();

    while let Some(msg) = read.next().await {
        let msg = msg?;

        let text = match msg {
            Message::Text(t) => t,
            Message::Ping(_) => continue,
            Message::Pong(_) => continue,
            Message::Close(_) => {
                info!("pumpfun stream: server sent close frame");
                break;
            }
            _ => continue,
        };

        // Try to parse as migration event
        let event: MigrationEvent = match serde_json::from_str(&text) {
            Ok(e) => e,
            Err(_) => {
                // Might be a subscription confirmation or other message
                continue;
            }
        };

        if let Some(mint) = event.get_mint() {
            // Dedup check
            if seen_set.contains(mint) {
                continue;
            }

            let ts = chrono::Utc::now().timestamp();
            seen.push((mint.to_string(), ts));
            seen_set.insert(mint.to_string());

            info!(
                mint = mint,
                "pumpfun stream: token graduated from bonding curve"
            );

            let token = GraduatedToken {
                mint: mint.to_string(),
                received_at: ts,
            };

            // Non-blocking send — if channel is full, skip (scanner will catch it)
            if tx.try_send(token).is_err() {
                warn!("pumpfun stream: channel full, dropping graduated token");
            }
        }
    }

    Ok(())
}
