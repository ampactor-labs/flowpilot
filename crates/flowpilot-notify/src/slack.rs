//! Slack webhook notification implementation.
//!
//! Sends alerts, trade notifications, and daily reports to Slack using
//! incoming webhooks and Block Kit formatting for rich message layouts.
//!
//! ## Features
//!
//! - Block Kit formatting with sections, dividers, and context
//! - Color-coded attachments by severity
//! - Optional @channel mention on critical alerts
//! - Retry logic for transient failures
//!
//! ## Example
//!
//! ```rust,ignore
//! use flowpilot_notify::slack::SlackNotifier;
//! use flowpilot_core::types::Alert;
//!
//! let notifier = SlackNotifier::new(&slack_config)?;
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

/// Configuration for Slack webhook notifications.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SlackConfig {
    /// Whether Slack notifications are active.
    #[serde(default)]
    pub enabled: bool,
    /// Slack incoming webhook URL.
    pub webhook_url: Option<String>,
    /// Channel override (optional, webhook default used if not set).
    pub channel: Option<String>,
    /// Bot username shown in Slack.
    #[serde(default = "default_username")]
    pub username: String,
    /// Emoji icon for the bot (e.g., ":robot_face:").
    #[serde(default = "default_icon_emoji")]
    pub icon_emoji: String,
    /// Whether to use @channel on critical alerts.
    #[serde(default)]
    pub mention_channel_on_critical: bool,
}

fn default_username() -> String {
    "Flowpilot".into()
}

fn default_icon_emoji() -> String {
    ":chart_with_upwards_trend:".into()
}

impl Default for SlackConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            channel: None,
            username: default_username(),
            icon_emoji: default_icon_emoji(),
            mention_channel_on_critical: false,
        }
    }
}

/// Slack message payload using Block Kit format.
#[derive(Debug, Serialize)]
struct SlackMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    username: String,
    icon_emoji: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    blocks: Vec<SlackBlock>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<SlackAttachment>,
}

/// Slack Block Kit block types.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SlackBlock {
    Section {
        text: SlackText,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        fields: Vec<SlackText>,
    },
    Divider,
    Context {
        elements: Vec<SlackText>,
    },
    Header {
        text: SlackText,
    },
}

/// Slack text object (markdown or plain text).
#[derive(Debug, Serialize)]
struct SlackText {
    #[serde(rename = "type")]
    text_type: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    emoji: Option<bool>,
}

impl SlackText {
    fn mrkdwn(text: impl Into<String>) -> Self {
        Self {
            text_type: "mrkdwn".into(),
            text: text.into(),
            emoji: None,
        }
    }

    fn plain(text: impl Into<String>) -> Self {
        Self {
            text_type: "plain_text".into(),
            text: text.into(),
            emoji: Some(true),
        }
    }
}

/// Slack attachment for color-coded messages.
#[derive(Debug, Serialize)]
struct SlackAttachment {
    color: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    blocks: Vec<SlackBlock>,
}

/// Slack notification sender implementing the `Notifier` trait.
pub struct SlackNotifier {
    client: Client,
    config: SlackConfig,
    retry_config: RetryConfig,
}

impl SlackNotifier {
    /// Create a new SlackNotifier from config.
    ///
    /// ## Errors
    /// Returns an error if the webhook URL is missing when enabled.
    pub fn new(config: &SlackConfig) -> Result<Self, FlowpilotError> {
        if config.enabled && config.webhook_url.is_none() {
            return Err(FlowpilotError::Config(
                "Slack enabled but webhook_url not provided".into(),
            ));
        }

        let client = Client::new();

        info!(
            enabled = config.enabled,
            channel = config.channel.as_deref().unwrap_or("default"),
            "slack notifier initialized"
        );

        Ok(Self {
            client,
            config: config.clone(),
            retry_config: RetryConfig::default(),
        })
    }

    /// Create a new SlackNotifier with custom retry configuration.
    pub fn with_retry(
        config: &SlackConfig,
        retry_config: RetryConfig,
    ) -> Result<Self, FlowpilotError> {
        let mut notifier = Self::new(config)?;
        notifier.retry_config = retry_config;
        Ok(notifier)
    }

    /// Whether Slack notifications are enabled.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Get color for alert severity.
    fn color_for_severity(severity: &AlertSeverity) -> &'static str {
        match severity {
            AlertSeverity::Info => "#36a64f",     // Green
            AlertSeverity::Warning => "#ffc107",  // Yellow/amber
            AlertSeverity::Critical => "#dc3545", // Red
        }
    }

    /// Get emoji for alert severity.
    fn emoji_for_severity(severity: &AlertSeverity) -> &'static str {
        match severity {
            AlertSeverity::Info => ":information_source:",
            AlertSeverity::Warning => ":warning:",
            AlertSeverity::Critical => ":rotating_light:",
        }
    }

    /// Send a webhook message with retry logic.
    async fn send_webhook(&self, message: &SlackMessage) -> Result<(), FlowpilotError> {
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
                    "retrying slack webhook"
                );
                tokio::time::sleep(delay).await;
            }

            match self.client.post(webhook_url).json(message).send().await {
                Ok(response) => {
                    if response.status().is_success() {
                        debug!("slack webhook sent successfully");
                        return Ok(());
                    }

                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();

                    // Rate limiting - wait and retry
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        warn!(status = %status, "slack rate limited, will retry");
                        last_error = Some(FlowpilotError::Notification(format!(
                            "Slack rate limited: {status}"
                        )));
                        continue;
                    }

                    // Client error - don't retry
                    if status.is_client_error() {
                        error!(status = %status, body = %body, "slack webhook client error");
                        return Err(FlowpilotError::Notification(format!(
                            "Slack webhook failed: {status} - {body}"
                        )));
                    }

                    // Server error - retry
                    warn!(status = %status, body = %body, "slack webhook server error, will retry");
                    last_error = Some(FlowpilotError::Notification(format!(
                        "Slack webhook failed: {status}"
                    )));
                }
                Err(e) => {
                    warn!(error = %e, "slack webhook request failed, will retry");
                    last_error = Some(FlowpilotError::Notification(e.to_string()));
                }
            }
        }

        Err(last_error.unwrap_or_else(|| FlowpilotError::Notification("Unknown error".into())))
    }
}

#[async_trait]
impl Notifier for SlackNotifier {
    async fn send_alert(&self, alert: Alert) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("slack notifications disabled, skipping alert");
            return Ok(());
        }

        let severity_label = match alert.severity {
            AlertSeverity::Info => "Info",
            AlertSeverity::Warning => "Warning",
            AlertSeverity::Critical => "Critical",
        };

        let emoji = Self::emoji_for_severity(&alert.severity);
        let color = Self::color_for_severity(&alert.severity);

        // Build Block Kit blocks
        let mut blocks = vec![
            SlackBlock::Header {
                text: SlackText::plain(format!("{emoji} {}", alert.title)),
            },
            SlackBlock::Section {
                text: SlackText::mrkdwn(&alert.message),
                fields: vec![],
            },
        ];

        // Add strategy field if present
        let mut context_elements = vec![SlackText::mrkdwn(format!("*Severity:* {severity_label}"))];

        if let Some(strategy) = &alert.strategy {
            context_elements.push(SlackText::mrkdwn(format!("*Strategy:* {strategy}")));
        }

        context_elements.push(SlackText::mrkdwn(format!(
            "*Time:* {}",
            alert.timestamp.format("%Y-%m-%d %H:%M:%S UTC")
        )));

        blocks.push(SlackBlock::Context {
            elements: context_elements,
        });

        // Add @channel mention for critical alerts
        let text = if matches!(alert.severity, AlertSeverity::Critical)
            && self.config.mention_channel_on_critical
        {
            Some("<!channel> Critical alert triggered".into())
        } else {
            None
        };

        let message = SlackMessage {
            channel: self.config.channel.clone(),
            username: self.config.username.clone(),
            icon_emoji: self.config.icon_emoji.clone(),
            text,
            blocks: vec![],
            attachments: vec![SlackAttachment {
                color: color.into(),
                blocks,
            }],
        };

        self.send_webhook(&message).await
    }

    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("slack notifications disabled, skipping trade");
            return Ok(());
        }

        let side = match trade.side {
            flowpilot_core::types::OrderSide::Buy => "BUY",
            flowpilot_core::types::OrderSide::Sell => "SELL",
        };

        let side_emoji = match trade.side {
            flowpilot_core::types::OrderSide::Buy => ":chart_with_upwards_trend:",
            flowpilot_core::types::OrderSide::Sell => ":chart_with_downwards_trend:",
        };

        let color = match trade.side {
            flowpilot_core::types::OrderSide::Buy => "#36a64f", // Green
            flowpilot_core::types::OrderSide::Sell => "#dc3545", // Red
        };

        let blocks = vec![
            SlackBlock::Header {
                text: SlackText::plain(format!("{side_emoji} Trade Executed")),
            },
            SlackBlock::Section {
                text: SlackText::mrkdwn(format!(
                    "*{side}* `{qty}` {base}/{quote} @ `{price}`",
                    qty = trade.quantity,
                    base = trade.pair.base,
                    quote = trade.pair.quote,
                    price = trade.price,
                )),
                fields: vec![],
            },
            SlackBlock::Section {
                text: SlackText::mrkdwn(""),
                fields: vec![
                    SlackText::mrkdwn(format!("*Side*\n{side}")),
                    SlackText::mrkdwn(format!("*Pair*\n{}", trade.pair)),
                    SlackText::mrkdwn(format!("*Quantity*\n{}", trade.quantity)),
                    SlackText::mrkdwn(format!("*Price*\n{}", trade.price)),
                    SlackText::mrkdwn(format!("*Fee*\n{} {}", trade.fee, trade.fee_asset)),
                    SlackText::mrkdwn(format!("*Strategy*\n{}", trade.strategy)),
                ],
            },
            SlackBlock::Context {
                elements: vec![SlackText::mrkdwn(format!(
                    "*Time:* {}",
                    trade.timestamp.format("%Y-%m-%d %H:%M:%S UTC")
                ))],
            },
        ];

        let message = SlackMessage {
            channel: self.config.channel.clone(),
            username: self.config.username.clone(),
            icon_emoji: self.config.icon_emoji.clone(),
            text: None,
            blocks: vec![],
            attachments: vec![SlackAttachment {
                color: color.into(),
                blocks,
            }],
        };

        self.send_webhook(&message).await
    }

    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("slack notifications disabled, skipping daily report");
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

        // Color based on P&L
        let color = if report.realized_pnl > rust_decimal::Decimal::ZERO {
            "#36a64f" // Green
        } else if report.realized_pnl < rust_decimal::Decimal::ZERO {
            "#dc3545" // Red
        } else {
            "#6c757d" // Grey
        };

        let pnl_emoji = if report.realized_pnl > rust_decimal::Decimal::ZERO {
            ":money_with_wings:"
        } else if report.realized_pnl < rust_decimal::Decimal::ZERO {
            ":chart_with_downwards_trend:"
        } else {
            ":balance_scale:"
        };

        let mut blocks = vec![
            SlackBlock::Header {
                text: SlackText::plain(format!("{pnl_emoji} Daily Report - {}", report.date)),
            },
            SlackBlock::Section {
                text: SlackText::mrkdwn(""),
                fields: vec![
                    SlackText::mrkdwn(format!("*Realized P&L*\n`{}`", report.realized_pnl)),
                    SlackText::mrkdwn(format!("*Unrealized P&L*\n`{}`", report.unrealized_pnl)),
                    SlackText::mrkdwn(format!("*Portfolio Value*\n`{}`", report.portfolio_value)),
                    SlackText::mrkdwn(format!("*Total Trades*\n{}", report.total_trades)),
                    SlackText::mrkdwn(format!(
                        "*Win Rate*\n{} ({}/{})",
                        win_rate, report.winning_trades, report.total_trades
                    )),
                    SlackText::mrkdwn(format!("*Drawdown*\n{}%", report.drawdown_pct)),
                ],
            },
            SlackBlock::Section {
                text: SlackText::mrkdwn(format!("*Fees Paid:* `{}`", report.fees_paid)),
                fields: vec![],
            },
        ];

        // Add strategy breakdown
        if !report.strategies.is_empty() {
            blocks.push(SlackBlock::Divider);
            blocks.push(SlackBlock::Section {
                text: SlackText::mrkdwn("*Strategy Breakdown*"),
                fields: vec![],
            });

            for s in &report.strategies {
                blocks.push(SlackBlock::Section {
                    text: SlackText::mrkdwn(format!(
                        "*{}* | `{:?}` | P&L: `{}` | Trades: {}",
                        s.name, s.state, s.realized_pnl, s.total_trades
                    )),
                    fields: vec![],
                });
            }
        }

        let message = SlackMessage {
            channel: self.config.channel.clone(),
            username: self.config.username.clone(),
            icon_emoji: self.config.icon_emoji.clone(),
            text: None,
            blocks: vec![],
            attachments: vec![SlackAttachment {
                color: color.into(),
                blocks,
            }],
        };

        self.send_webhook(&message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slack_config_default() {
        let config = SlackConfig::default();
        assert!(!config.enabled);
        assert!(config.webhook_url.is_none());
        assert_eq!(config.username, "Flowpilot");
        assert_eq!(config.icon_emoji, ":chart_with_upwards_trend:");
        assert!(!config.mention_channel_on_critical);
    }

    #[test]
    fn test_slack_notifier_disabled() {
        let config = SlackConfig::default();
        let notifier = SlackNotifier::new(&config).unwrap();
        assert!(!notifier.is_enabled());
    }

    #[test]
    fn test_slack_notifier_enabled_without_url_fails() {
        let config = SlackConfig {
            enabled: true,
            webhook_url: None,
            ..Default::default()
        };
        let result = SlackNotifier::new(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_slack_notifier_enabled_with_url() {
        let config = SlackConfig {
            enabled: true,
            webhook_url: Some("https://hooks.slack.com/services/T00/B00/XXX".into()),
            ..Default::default()
        };
        let notifier = SlackNotifier::new(&config).unwrap();
        assert!(notifier.is_enabled());
    }

    #[test]
    fn test_color_for_severity() {
        assert_eq!(
            SlackNotifier::color_for_severity(&AlertSeverity::Info),
            "#36a64f"
        );
        assert_eq!(
            SlackNotifier::color_for_severity(&AlertSeverity::Warning),
            "#ffc107"
        );
        assert_eq!(
            SlackNotifier::color_for_severity(&AlertSeverity::Critical),
            "#dc3545"
        );
    }

    #[test]
    fn test_emoji_for_severity() {
        assert_eq!(
            SlackNotifier::emoji_for_severity(&AlertSeverity::Info),
            ":information_source:"
        );
        assert_eq!(
            SlackNotifier::emoji_for_severity(&AlertSeverity::Warning),
            ":warning:"
        );
        assert_eq!(
            SlackNotifier::emoji_for_severity(&AlertSeverity::Critical),
            ":rotating_light:"
        );
    }
}
