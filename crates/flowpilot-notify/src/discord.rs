//! Discord webhook notification implementation.
//!
//! Sends alerts, trade notifications, and daily reports to Discord using
//! webhook URLs and rich embed formatting. Supports color-coded embeds by
//! severity and @mentions on critical alerts.
//!
//! ## Features
//!
//! - Rich embed formatting with color-coded severity
//! - Optional @mention for critical alerts
//! - Customizable embed colors per severity level
//! - Retry logic for transient failures
//!
//! ## Example
//!
//! ```rust,ignore
//! use flowpilot_notify::discord::DiscordNotifier;
//! use flowpilot_core::types::Alert;
//!
//! let notifier = DiscordNotifier::new(&discord_config)?;
//! notifier.send_alert(Alert::critical("Risk", "Drawdown exceeded")).await?;
//! ```

use async_trait::async_trait;
use reqwest::Client;
use serde::Serialize;
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Notifier;
use flowpilot_core::types::{Alert, AlertSeverity, DailyReport, Trade};

use crate::retry::RetryConfig;

/// Configuration for Discord webhook notifications.
///
/// ## Parameters
/// - `enabled`: Whether Discord notifications are active. Default: false.
/// - `webhook_url`: Discord webhook URL. Required if enabled.
/// - `color_info`: Embed color for info alerts (decimal). Default: 3447003 (blue).
/// - `color_warning`: Embed color for warning alerts. Default: 16776960 (yellow).
/// - `color_critical`: Embed color for critical alerts. Default: 15158332 (red).
/// - `mention_on_critical`: User/role ID to @mention on critical. Optional.
/// - `username`: Bot username shown in Discord. Default: "Flowpilot".
/// - `avatar_url`: Bot avatar URL. Optional.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct DiscordConfig {
    #[serde(default)]
    pub enabled: bool,
    pub webhook_url: Option<String>,
    #[serde(default = "default_color_info")]
    pub color_info: u32,
    #[serde(default = "default_color_warning")]
    pub color_warning: u32,
    #[serde(default = "default_color_critical")]
    pub color_critical: u32,
    pub mention_on_critical: Option<String>,
    #[serde(default = "default_username")]
    pub username: String,
    pub avatar_url: Option<String>,
}

fn default_color_info() -> u32 {
    3447003 // Blue (#3498DB)
}

fn default_color_warning() -> u32 {
    16776960 // Yellow (#FFFF00)
}

fn default_color_critical() -> u32 {
    15158332 // Red (#E74C3C)
}

fn default_username() -> String {
    "Flowpilot".into()
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            color_info: default_color_info(),
            color_warning: default_color_warning(),
            color_critical: default_color_critical(),
            mention_on_critical: None,
            username: default_username(),
            avatar_url: None,
        }
    }
}

/// Discord webhook message payload.
#[derive(Debug, Serialize)]
struct DiscordMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
    embeds: Vec<DiscordEmbed>,
}

/// Discord embed object for rich formatting.
#[derive(Debug, Serialize)]
struct DiscordEmbed {
    title: String,
    description: String,
    color: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fields: Vec<DiscordField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    footer: Option<DiscordFooter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
}

/// Discord embed field for structured data.
#[derive(Debug, Serialize)]
struct DiscordField {
    name: String,
    value: String,
    inline: bool,
}

/// Discord embed footer.
#[derive(Debug, Serialize)]
struct DiscordFooter {
    text: String,
}

/// Discord notification sender implementing the `Notifier` trait.
///
/// Sends notifications via Discord webhooks with rich embed formatting.
pub struct DiscordNotifier {
    client: Client,
    config: DiscordConfig,
    retry_config: RetryConfig,
}

impl DiscordNotifier {
    /// Create a new DiscordNotifier from config.
    ///
    /// ## Errors
    /// Returns an error if the webhook URL is missing when enabled.
    pub fn new(config: &DiscordConfig) -> Result<Self, FlowpilotError> {
        if config.enabled && config.webhook_url.is_none() {
            return Err(FlowpilotError::Config(
                "Discord enabled but webhook_url not provided".into(),
            ));
        }

        let client = Client::new();

        info!(
            enabled = config.enabled,
            mention_on_critical = config.mention_on_critical.is_some(),
            "discord notifier initialized"
        );

        Ok(Self {
            client,
            config: config.clone(),
            retry_config: RetryConfig::default(),
        })
    }

    /// Create a new DiscordNotifier with custom retry configuration.
    pub fn with_retry(
        config: &DiscordConfig,
        retry_config: RetryConfig,
    ) -> Result<Self, FlowpilotError> {
        let mut notifier = Self::new(config)?;
        notifier.retry_config = retry_config;
        Ok(notifier)
    }

    /// Whether Discord notifications are enabled.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Get color for alert severity.
    fn color_for_severity(&self, severity: &AlertSeverity) -> u32 {
        match severity {
            AlertSeverity::Info => self.config.color_info,
            AlertSeverity::Warning => self.config.color_warning,
            AlertSeverity::Critical => self.config.color_critical,
        }
    }

    /// Send a webhook message with retry logic.
    async fn send_webhook(&self, message: &DiscordMessage) -> Result<(), FlowpilotError> {
        let webhook_url = match &self.config.webhook_url {
            Some(url) => url,
            None => return Ok(()), // Not configured, silently skip
        };

        let mut last_error = None;
        for attempt in 0..=self.retry_config.max_retries {
            if attempt > 0 {
                let delay = self.retry_config.delay_for_attempt(attempt);
                debug!(
                    attempt,
                    delay_ms = delay.as_millis(),
                    "retrying discord webhook"
                );
                tokio::time::sleep(delay).await;
            }

            match self.client.post(webhook_url).json(message).send().await {
                Ok(response) => {
                    if response.status().is_success() {
                        debug!("discord webhook sent successfully");
                        return Ok(());
                    }

                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();

                    // Rate limiting - wait and retry
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        warn!(status = %status, "discord rate limited, will retry");
                        last_error = Some(FlowpilotError::Notification(format!(
                            "Discord rate limited: {status}"
                        )));
                        continue;
                    }

                    // Client error - don't retry
                    if status.is_client_error() {
                        error!(status = %status, body = %body, "discord webhook client error");
                        return Err(FlowpilotError::Notification(format!(
                            "Discord webhook failed: {status} - {body}"
                        )));
                    }

                    // Server error - retry
                    warn!(status = %status, body = %body, "discord webhook server error, will retry");
                    last_error = Some(FlowpilotError::Notification(format!(
                        "Discord webhook failed: {status}"
                    )));
                }
                Err(e) => {
                    warn!(error = %e, "discord webhook request failed, will retry");
                    last_error = Some(FlowpilotError::Notification(e.to_string()));
                }
            }
        }

        Err(last_error.unwrap_or_else(|| FlowpilotError::Notification("Unknown error".into())))
    }
}

#[async_trait]
impl Notifier for DiscordNotifier {
    async fn send_alert(&self, alert_msg: Alert) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("discord notifications disabled, skipping alert");
            return Ok(());
        }

        let severity_label = match alert_msg.severity {
            AlertSeverity::Info => "INFO",
            AlertSeverity::Warning => "WARNING",
            AlertSeverity::Critical => "CRITICAL",
        };

        let color = self.color_for_severity(&alert_msg.severity);

        let mut fields = Vec::new();
        if let Some(strategy) = &alert_msg.strategy {
            fields.push(DiscordField {
                name: "Strategy".into(),
                value: strategy.clone(),
                inline: true,
            });
        }
        fields.push(DiscordField {
            name: "Severity".into(),
            value: severity_label.into(),
            inline: true,
        });

        let embed = DiscordEmbed {
            title: alert_msg.title.clone(),
            description: alert_msg.message.clone(),
            color,
            fields,
            footer: Some(DiscordFooter {
                text: "Flowpilot Trading Platform".into(),
            }),
            timestamp: Some(alert_msg.timestamp.to_rfc3339()),
        };

        // Add @mention for critical alerts
        let content = if matches!(alert_msg.severity, AlertSeverity::Critical) {
            self.config
                .mention_on_critical
                .as_ref()
                .map(|id| format!("<@{id}>"))
        } else {
            None
        };

        let message = DiscordMessage {
            content,
            username: self.config.username.clone(),
            avatar_url: self.config.avatar_url.clone(),
            embeds: vec![embed],
        };

        self.send_webhook(&message).await
    }

    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("discord notifications disabled, skipping trade");
            return Ok(());
        }

        let side = match trade.side {
            flowpilot_core::types::OrderSide::Buy => "BUY",
            flowpilot_core::types::OrderSide::Sell => "SELL",
        };

        let color = match trade.side {
            flowpilot_core::types::OrderSide::Buy => 3066993, // Green
            flowpilot_core::types::OrderSide::Sell => 15158332, // Red
        };

        let fields = vec![
            DiscordField {
                name: "Side".into(),
                value: side.into(),
                inline: true,
            },
            DiscordField {
                name: "Pair".into(),
                value: trade.pair.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Quantity".into(),
                value: trade.quantity.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Price".into(),
                value: trade.price.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Fee".into(),
                value: format!("{} {}", trade.fee, trade.fee_asset),
                inline: true,
            },
            DiscordField {
                name: "Strategy".into(),
                value: trade.strategy.clone(),
                inline: true,
            },
        ];

        let embed = DiscordEmbed {
            title: "Trade Executed".into(),
            description: format!(
                "{} {} {} @ {}",
                side, trade.quantity, trade.pair.base, trade.price
            ),
            color,
            fields,
            footer: Some(DiscordFooter {
                text: "Flowpilot Trading Platform".into(),
            }),
            timestamp: Some(trade.timestamp.to_rfc3339()),
        };

        let message = DiscordMessage {
            content: None,
            username: self.config.username.clone(),
            avatar_url: self.config.avatar_url.clone(),
            embeds: vec![embed],
        };

        self.send_webhook(&message).await
    }

    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("discord notifications disabled, skipping daily report");
            return Ok(());
        }

        let win_rate = if report.total_trades > 0 {
            let rate = rust_decimal::Decimal::from(report.winning_trades)
                * rust_decimal::Decimal::ONE_HUNDRED
                / rust_decimal::Decimal::from(report.total_trades);
            format!("{rate:.1}%")
        } else {
            "N/A".to_string()
        };

        // Green if profit, red if loss, grey if break-even
        let color = if report.realized_pnl > rust_decimal::Decimal::ZERO {
            3066993 // Green
        } else if report.realized_pnl < rust_decimal::Decimal::ZERO {
            15158332 // Red
        } else {
            9807270 // Grey
        };

        let fields = vec![
            DiscordField {
                name: "Realized P&L".into(),
                value: report.realized_pnl.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Unrealized P&L".into(),
                value: report.unrealized_pnl.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Portfolio Value".into(),
                value: report.portfolio_value.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Total Trades".into(),
                value: report.total_trades.to_string(),
                inline: true,
            },
            DiscordField {
                name: "Win Rate".into(),
                value: format!(
                    "{} ({}/{})",
                    win_rate, report.winning_trades, report.total_trades
                ),
                inline: true,
            },
            DiscordField {
                name: "Drawdown".into(),
                value: format!("{}%", report.drawdown_pct),
                inline: true,
            },
            DiscordField {
                name: "Fees Paid".into(),
                value: report.fees_paid.to_string(),
                inline: true,
            },
        ];

        let mut description = String::new();
        if !report.strategies.is_empty() {
            description.push_str("**Strategy Breakdown:**\n");
            for s in &report.strategies {
                description.push_str(&format!(
                    "- **{}**: {:?} | P&L: {} | Trades: {}\n",
                    s.name, s.state, s.realized_pnl, s.total_trades
                ));
            }
        }

        let embed = DiscordEmbed {
            title: format!("Daily Report - {}", report.date),
            description,
            color,
            fields,
            footer: Some(DiscordFooter {
                text: "Flowpilot Trading Platform".into(),
            }),
            timestamp: None,
        };

        let message = DiscordMessage {
            content: None,
            username: self.config.username.clone(),
            avatar_url: self.config.avatar_url.clone(),
            embeds: vec![embed],
        };

        self.send_webhook(&message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_discord_config_default() {
        let config = DiscordConfig::default();
        assert!(!config.enabled);
        assert!(config.webhook_url.is_none());
        assert_eq!(config.color_info, 3447003);
        assert_eq!(config.color_warning, 16776960);
        assert_eq!(config.color_critical, 15158332);
        assert_eq!(config.username, "Flowpilot");
    }

    #[test]
    fn test_discord_notifier_disabled() {
        let config = DiscordConfig::default();
        let notifier = DiscordNotifier::new(&config).unwrap();
        assert!(!notifier.is_enabled());
    }

    #[test]
    fn test_discord_notifier_enabled_without_url_fails() {
        let config = DiscordConfig {
            enabled: true,
            webhook_url: None,
            ..Default::default()
        };
        let result = DiscordNotifier::new(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_discord_notifier_enabled_with_url() {
        let config = DiscordConfig {
            enabled: true,
            webhook_url: Some("https://discord.com/api/webhooks/123/abc".into()),
            ..Default::default()
        };
        let notifier = DiscordNotifier::new(&config).unwrap();
        assert!(notifier.is_enabled());
    }

    #[test]
    fn test_color_for_severity() {
        let config = DiscordConfig {
            enabled: true,
            webhook_url: Some("https://discord.com/api/webhooks/123/abc".into()),
            color_info: 100,
            color_warning: 200,
            color_critical: 300,
            ..Default::default()
        };
        let notifier = DiscordNotifier::new(&config).unwrap();

        assert_eq!(notifier.color_for_severity(&AlertSeverity::Info), 100);
        assert_eq!(notifier.color_for_severity(&AlertSeverity::Warning), 200);
        assert_eq!(notifier.color_for_severity(&AlertSeverity::Critical), 300);
    }
}
