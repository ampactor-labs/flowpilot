//! Generic webhook notification implementation.
//!
//! Provides a flexible webhook notifier that supports multiple integrations
//! including PagerDuty, Datadog, and custom endpoints with template-based
//! payload formatting.
//!
//! ## Features
//!
//! - Multiple webhook presets (PagerDuty, Datadog, custom JSON)
//! - Template variables for dynamic payloads
//! - Custom HTTP headers and authentication
//! - Severity-based routing
//! - Retry logic for transient failures
//!
//! ## Example
//!
//! ```rust,ignore
//! use flowpilot_notify::webhook::{GenericWebhook, WebhookConfig, WebhookPreset};
//! use flowpilot_core::types::Alert;
//!
//! let config = WebhookConfig {
//!     enabled: true,
//!     url: "https://events.pagerduty.com/v2/enqueue".into(),
//!     preset: WebhookPreset::PagerDuty,
//!     routing_key: Some("your-routing-key".into()),
//!     ..Default::default()
//! };
//! let notifier = GenericWebhook::new(&config)?;
//! notifier.send_alert(Alert::critical("Risk", "Drawdown exceeded")).await?;
//! ```

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Notifier;
use flowpilot_core::types::{Alert, AlertSeverity, DailyReport, Trade};

use crate::retry::RetryConfig;

/// Preset webhook formats for common integrations.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WebhookPreset {
    /// PagerDuty Events API v2.
    PagerDuty,
    /// Datadog Events API.
    Datadog,
    /// Custom JSON payload using template.
    #[default]
    Custom,
}

/// Configuration for generic webhook notifications.
#[derive(Debug, Clone, Deserialize)]
pub struct WebhookConfig {
    /// Whether this webhook is active.
    #[serde(default)]
    pub enabled: bool,
    /// Webhook endpoint URL.
    pub url: Option<String>,
    /// Preset format to use.
    #[serde(default)]
    pub preset: WebhookPreset,
    /// PagerDuty routing key (required for PagerDuty preset).
    pub routing_key: Option<String>,
    /// Datadog API key (required for Datadog preset).
    pub api_key: Option<String>,
    /// Custom HTTP headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Custom JSON template for Custom preset.
    /// Supports template variables: {{severity}}, {{title}}, {{message}}, {{timestamp}}, {{strategy}}
    pub template: Option<String>,
    /// Minimum severity to trigger this webhook.
    #[serde(default = "default_min_severity")]
    pub min_severity: WebhookSeverityFilter,
    /// Source identifier for the alert.
    #[serde(default = "default_source")]
    pub source: String,
}

fn default_min_severity() -> WebhookSeverityFilter {
    WebhookSeverityFilter::Info
}

fn default_source() -> String {
    "flowpilot".into()
}

/// Severity filter for webhook routing.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum WebhookSeverityFilter {
    #[default]
    Info,
    Warning,
    Critical,
}

impl From<&AlertSeverity> for WebhookSeverityFilter {
    fn from(severity: &AlertSeverity) -> Self {
        match severity {
            AlertSeverity::Info => WebhookSeverityFilter::Info,
            AlertSeverity::Warning => WebhookSeverityFilter::Warning,
            AlertSeverity::Critical => WebhookSeverityFilter::Critical,
        }
    }
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            preset: WebhookPreset::Custom,
            routing_key: None,
            api_key: None,
            headers: HashMap::new(),
            template: None,
            min_severity: default_min_severity(),
            source: default_source(),
        }
    }
}

/// Generic webhook notification sender.
pub struct GenericWebhook {
    client: Client,
    config: WebhookConfig,
    retry_config: RetryConfig,
}

impl GenericWebhook {
    /// Create a new GenericWebhook from config.
    ///
    /// ## Errors
    /// Returns an error if required fields are missing for the selected preset.
    pub fn new(config: &WebhookConfig) -> Result<Self, FlowpilotError> {
        if config.enabled {
            if config.url.is_none() {
                return Err(FlowpilotError::Config(
                    "Webhook enabled but url not provided".into(),
                ));
            }

            match config.preset {
                WebhookPreset::PagerDuty => {
                    if config.routing_key.is_none() {
                        return Err(FlowpilotError::Config(
                            "PagerDuty preset requires routing_key".into(),
                        ));
                    }
                }
                WebhookPreset::Datadog => {
                    if config.api_key.is_none() {
                        return Err(FlowpilotError::Config(
                            "Datadog preset requires api_key".into(),
                        ));
                    }
                }
                WebhookPreset::Custom => {}
            }
        }

        let client = Client::new();

        info!(
            enabled = config.enabled,
            preset = ?config.preset,
            min_severity = ?config.min_severity,
            "generic webhook notifier initialized"
        );

        Ok(Self {
            client,
            config: config.clone(),
            retry_config: RetryConfig::default(),
        })
    }

    /// Create a new GenericWebhook with custom retry configuration.
    pub fn with_retry(
        config: &WebhookConfig,
        retry_config: RetryConfig,
    ) -> Result<Self, FlowpilotError> {
        let mut notifier = Self::new(config)?;
        notifier.retry_config = retry_config;
        Ok(notifier)
    }

    /// Whether this webhook is enabled.
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Check if the alert meets minimum severity threshold.
    fn meets_severity_threshold(&self, severity: &AlertSeverity) -> bool {
        let filter: WebhookSeverityFilter = severity.into();
        filter >= self.config.min_severity
    }

    /// Build payload for PagerDuty Events API v2.
    fn build_pagerduty_payload(&self, alert: &Alert) -> Value {
        let severity = match alert.severity {
            AlertSeverity::Info => "info",
            AlertSeverity::Warning => "warning",
            AlertSeverity::Critical => "critical",
        };

        let mut custom_details = json!({
            "timestamp": alert.timestamp.to_rfc3339(),
        });

        if let Some(strategy) = &alert.strategy {
            custom_details["strategy"] = json!(strategy);
        }

        json!({
            "routing_key": self.config.routing_key,
            "event_action": "trigger",
            "dedup_key": format!("flowpilot-{}-{}", alert.title, alert.timestamp.timestamp()),
            "payload": {
                "summary": format!("{}: {}", alert.title, alert.message),
                "source": self.config.source,
                "severity": severity,
                "timestamp": alert.timestamp.to_rfc3339(),
                "custom_details": custom_details
            }
        })
    }

    /// Build payload for Datadog Events API.
    fn build_datadog_payload(&self, alert: &Alert) -> Value {
        let alert_type = match alert.severity {
            AlertSeverity::Info => "info",
            AlertSeverity::Warning => "warning",
            AlertSeverity::Critical => "error",
        };

        let mut tags = vec![
            format!("source:{}", self.config.source),
            format!("severity:{alert_type}"),
        ];

        if let Some(strategy) = &alert.strategy {
            tags.push(format!("strategy:{strategy}"));
        }

        json!({
            "title": alert.title,
            "text": alert.message,
            "date_happened": alert.timestamp.timestamp(),
            "alert_type": alert_type,
            "source_type_name": "flowpilot",
            "tags": tags
        })
    }

    /// Build payload using custom template with variable substitution.
    fn build_custom_payload(&self, alert: &Alert) -> Value {
        let template = self.config.template.as_deref().unwrap_or(DEFAULT_TEMPLATE);

        let severity = match alert.severity {
            AlertSeverity::Info => "info",
            AlertSeverity::Warning => "warning",
            AlertSeverity::Critical => "critical",
        };

        let strategy = alert.strategy.as_deref().unwrap_or("");

        let payload = template
            .replace("{{severity}}", severity)
            .replace("{{title}}", &alert.title)
            .replace("{{message}}", &alert.message)
            .replace("{{timestamp}}", &alert.timestamp.to_rfc3339())
            .replace("{{strategy}}", strategy)
            .replace("{{source}}", &self.config.source);

        // Parse as JSON or wrap in a simple structure
        serde_json::from_str(&payload).unwrap_or_else(|_| {
            json!({
                "text": payload
            })
        })
    }

    /// Build trade notification payload.
    fn build_trade_payload(&self, trade: &Trade) -> Value {
        let side = match trade.side {
            flowpilot_core::types::OrderSide::Buy => "BUY",
            flowpilot_core::types::OrderSide::Sell => "SELL",
        };

        match self.config.preset {
            WebhookPreset::PagerDuty => {
                json!({
                    "routing_key": self.config.routing_key,
                    "event_action": "trigger",
                    "dedup_key": format!("flowpilot-trade-{}", trade.id),
                    "payload": {
                        "summary": format!("{} {} {} @ {}", side, trade.quantity, trade.pair, trade.price),
                        "source": self.config.source,
                        "severity": "info",
                        "timestamp": trade.timestamp.to_rfc3339(),
                        "custom_details": {
                            "trade_id": trade.id,
                            "order_id": trade.order_id,
                            "side": side,
                            "pair": trade.pair.to_string(),
                            "quantity": trade.quantity.to_string(),
                            "price": trade.price.to_string(),
                            "fee": trade.fee.to_string(),
                            "fee_asset": trade.fee_asset,
                            "strategy": trade.strategy
                        }
                    }
                })
            }
            WebhookPreset::Datadog => {
                json!({
                    "title": "Trade Executed",
                    "text": format!("{} {} {} @ {}", side, trade.quantity, trade.pair, trade.price),
                    "date_happened": trade.timestamp.timestamp(),
                    "alert_type": "info",
                    "source_type_name": "flowpilot",
                    "tags": [
                        format!("source:{}", self.config.source),
                        format!("side:{}", side.to_lowercase()),
                        format!("pair:{}", trade.pair),
                        format!("strategy:{}", trade.strategy)
                    ]
                })
            }
            WebhookPreset::Custom => {
                json!({
                    "event": "trade_executed",
                    "source": self.config.source,
                    "timestamp": trade.timestamp.to_rfc3339(),
                    "trade": {
                        "id": trade.id,
                        "order_id": trade.order_id,
                        "side": side,
                        "pair": trade.pair.to_string(),
                        "quantity": trade.quantity.to_string(),
                        "price": trade.price.to_string(),
                        "fee": trade.fee.to_string(),
                        "fee_asset": trade.fee_asset,
                        "strategy": trade.strategy
                    }
                })
            }
        }
    }

    /// Build daily report payload.
    fn build_report_payload(&self, report: &DailyReport) -> Value {
        let strategies: Vec<Value> = report
            .strategies
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "state": format!("{:?}", s.state),
                    "realized_pnl": s.realized_pnl.to_string(),
                    "total_trades": s.total_trades
                })
            })
            .collect();

        match self.config.preset {
            WebhookPreset::PagerDuty => {
                json!({
                    "routing_key": self.config.routing_key,
                    "event_action": "trigger",
                    "dedup_key": format!("flowpilot-report-{}", report.date),
                    "payload": {
                        "summary": format!("Daily Report {} | P&L: {}", report.date, report.realized_pnl),
                        "source": self.config.source,
                        "severity": "info",
                        "custom_details": {
                            "date": report.date.to_string(),
                            "realized_pnl": report.realized_pnl.to_string(),
                            "unrealized_pnl": report.unrealized_pnl.to_string(),
                            "total_trades": report.total_trades,
                            "winning_trades": report.winning_trades,
                            "losing_trades": report.losing_trades,
                            "fees_paid": report.fees_paid.to_string(),
                            "portfolio_value": report.portfolio_value.to_string(),
                            "drawdown_pct": report.drawdown_pct.to_string(),
                            "strategies": strategies
                        }
                    }
                })
            }
            WebhookPreset::Datadog => {
                json!({
                    "title": format!("Daily Report - {}", report.date),
                    "text": format!(
                        "P&L: {} | Trades: {} | Win Rate: {}%",
                        report.realized_pnl,
                        report.total_trades,
                        if report.total_trades > 0 {
                            (report.winning_trades as f64 / report.total_trades as f64 * 100.0) as u32
                        } else { 0 }
                    ),
                    "date_happened": chrono::Utc::now().timestamp(),
                    "alert_type": "info",
                    "source_type_name": "flowpilot",
                    "tags": [
                        format!("source:{}", self.config.source),
                        format!("date:{}", report.date)
                    ]
                })
            }
            WebhookPreset::Custom => {
                json!({
                    "event": "daily_report",
                    "source": self.config.source,
                    "timestamp": chrono::Utc::now().to_rfc3339(),
                    "report": {
                        "date": report.date.to_string(),
                        "realized_pnl": report.realized_pnl.to_string(),
                        "unrealized_pnl": report.unrealized_pnl.to_string(),
                        "total_trades": report.total_trades,
                        "winning_trades": report.winning_trades,
                        "losing_trades": report.losing_trades,
                        "fees_paid": report.fees_paid.to_string(),
                        "portfolio_value": report.portfolio_value.to_string(),
                        "drawdown_pct": report.drawdown_pct.to_string(),
                        "strategies": strategies
                    }
                })
            }
        }
    }

    /// Send a webhook request with retry logic.
    async fn send_webhook(&self, payload: &Value) -> Result<(), FlowpilotError> {
        let url = match &self.config.url {
            Some(url) => url,
            None => return Ok(()), // Not configured, silently skip
        };

        let mut last_error = None;
        for attempt in 0..=self.retry_config.max_retries {
            if attempt > 0 {
                let delay = self.retry_config.delay_for_attempt(attempt);
                debug!(attempt, delay_ms = delay.as_millis(), "retrying webhook");
                tokio::time::sleep(delay).await;
            }

            let mut request = self.client.post(url).json(payload);

            // Add custom headers
            for (key, value) in &self.config.headers {
                request = request.header(key, value);
            }

            // Add preset-specific headers
            if self.config.preset == WebhookPreset::Datadog
                && let Some(api_key) = &self.config.api_key
            {
                request = request.header("DD-API-KEY", api_key);
            }

            match request.send().await {
                Ok(response) => {
                    if response.status().is_success() {
                        debug!("webhook sent successfully");
                        return Ok(());
                    }

                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();

                    // Rate limiting - wait and retry
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        warn!(status = %status, "webhook rate limited, will retry");
                        last_error = Some(FlowpilotError::Notification(format!(
                            "Webhook rate limited: {status}"
                        )));
                        continue;
                    }

                    // Client error - don't retry
                    if status.is_client_error() {
                        error!(status = %status, body = %body, "webhook client error");
                        return Err(FlowpilotError::Notification(format!(
                            "Webhook failed: {status} - {body}"
                        )));
                    }

                    // Server error - retry
                    warn!(status = %status, body = %body, "webhook server error, will retry");
                    last_error = Some(FlowpilotError::Notification(format!(
                        "Webhook failed: {status}"
                    )));
                }
                Err(e) => {
                    warn!(error = %e, "webhook request failed, will retry");
                    last_error = Some(FlowpilotError::Notification(e.to_string()));
                }
            }
        }

        Err(last_error.unwrap_or_else(|| FlowpilotError::Notification("Unknown error".into())))
    }
}

/// Default custom template for alerts.
const DEFAULT_TEMPLATE: &str = r#"{
    "event": "alert",
    "severity": "{{severity}}",
    "title": "{{title}}",
    "message": "{{message}}",
    "timestamp": "{{timestamp}}",
    "strategy": "{{strategy}}",
    "source": "{{source}}"
}"#;

#[async_trait]
impl Notifier for GenericWebhook {
    async fn send_alert(&self, alert: Alert) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("webhook notifications disabled, skipping alert");
            return Ok(());
        }

        if !self.meets_severity_threshold(&alert.severity) {
            debug!(
                severity = ?alert.severity,
                min_severity = ?self.config.min_severity,
                "alert below severity threshold, skipping"
            );
            return Ok(());
        }

        let payload = match self.config.preset {
            WebhookPreset::PagerDuty => self.build_pagerduty_payload(&alert),
            WebhookPreset::Datadog => self.build_datadog_payload(&alert),
            WebhookPreset::Custom => self.build_custom_payload(&alert),
        };

        self.send_webhook(&payload).await
    }

    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("webhook notifications disabled, skipping trade");
            return Ok(());
        }

        // Trades are info level, check threshold
        if !self.meets_severity_threshold(&AlertSeverity::Info) {
            debug!("trade notifications below severity threshold");
            return Ok(());
        }

        let payload = self.build_trade_payload(trade);
        self.send_webhook(&payload).await
    }

    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError> {
        if !self.config.enabled {
            debug!("webhook notifications disabled, skipping daily report");
            return Ok(());
        }

        // Reports are info level, check threshold
        if !self.meets_severity_threshold(&AlertSeverity::Info) {
            debug!("daily reports below severity threshold");
            return Ok(());
        }

        let payload = self.build_report_payload(report);
        self.send_webhook(&payload).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_webhook_config_default() {
        let config = WebhookConfig::default();
        assert!(!config.enabled);
        assert!(config.url.is_none());
        assert_eq!(config.preset, WebhookPreset::Custom);
        assert_eq!(config.min_severity, WebhookSeverityFilter::Info);
        assert_eq!(config.source, "flowpilot");
    }

    #[test]
    fn test_webhook_notifier_disabled() {
        let config = WebhookConfig::default();
        let notifier = GenericWebhook::new(&config).unwrap();
        assert!(!notifier.is_enabled());
    }

    #[test]
    fn test_webhook_enabled_without_url_fails() {
        let config = WebhookConfig {
            enabled: true,
            url: None,
            ..Default::default()
        };
        let result = GenericWebhook::new(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_pagerduty_without_routing_key_fails() {
        let config = WebhookConfig {
            enabled: true,
            url: Some("https://events.pagerduty.com/v2/enqueue".into()),
            preset: WebhookPreset::PagerDuty,
            routing_key: None,
            ..Default::default()
        };
        let result = GenericWebhook::new(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_datadog_without_api_key_fails() {
        let config = WebhookConfig {
            enabled: true,
            url: Some("https://api.datadoghq.com/api/v1/events".into()),
            preset: WebhookPreset::Datadog,
            api_key: None,
            ..Default::default()
        };
        let result = GenericWebhook::new(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_severity_threshold() {
        let config = WebhookConfig {
            enabled: true,
            url: Some("https://example.com/webhook".into()),
            min_severity: WebhookSeverityFilter::Warning,
            ..Default::default()
        };
        let notifier = GenericWebhook::new(&config).unwrap();

        assert!(!notifier.meets_severity_threshold(&AlertSeverity::Info));
        assert!(notifier.meets_severity_threshold(&AlertSeverity::Warning));
        assert!(notifier.meets_severity_threshold(&AlertSeverity::Critical));
    }

    #[test]
    fn test_pagerduty_payload() {
        let config = WebhookConfig {
            enabled: true,
            url: Some("https://events.pagerduty.com/v2/enqueue".into()),
            preset: WebhookPreset::PagerDuty,
            routing_key: Some("test-routing-key".into()),
            ..Default::default()
        };
        let notifier = GenericWebhook::new(&config).unwrap();

        let alert = Alert::critical("Test Title", "Test message").with_strategy("grid");
        let payload = notifier.build_pagerduty_payload(&alert);

        assert_eq!(payload["routing_key"], "test-routing-key");
        assert_eq!(payload["event_action"], "trigger");
        assert_eq!(payload["payload"]["severity"], "critical");
        assert!(
            payload["payload"]["summary"]
                .as_str()
                .unwrap()
                .contains("Test Title")
        );
    }

    #[test]
    fn test_datadog_payload() {
        let config = WebhookConfig {
            enabled: true,
            url: Some("https://api.datadoghq.com/api/v1/events".into()),
            preset: WebhookPreset::Datadog,
            api_key: Some("test-api-key".into()),
            ..Default::default()
        };
        let notifier = GenericWebhook::new(&config).unwrap();

        let alert = Alert::warning("Test Title", "Test message");
        let payload = notifier.build_datadog_payload(&alert);

        assert_eq!(payload["title"], "Test Title");
        assert_eq!(payload["text"], "Test message");
        assert_eq!(payload["alert_type"], "warning");
    }

    #[test]
    fn test_custom_payload_default_template() {
        let config = WebhookConfig {
            enabled: true,
            url: Some("https://example.com/webhook".into()),
            preset: WebhookPreset::Custom,
            ..Default::default()
        };
        let notifier = GenericWebhook::new(&config).unwrap();

        let alert = Alert::info("Test Title", "Test message").with_strategy("arb");
        let payload = notifier.build_custom_payload(&alert);

        assert_eq!(payload["event"], "alert");
        assert_eq!(payload["severity"], "info");
        assert_eq!(payload["title"], "Test Title");
        assert_eq!(payload["message"], "Test message");
        assert_eq!(payload["strategy"], "arb");
    }

    #[test]
    fn test_severity_filter_ordering() {
        assert!(WebhookSeverityFilter::Info < WebhookSeverityFilter::Warning);
        assert!(WebhookSeverityFilter::Warning < WebhookSeverityFilter::Critical);
    }
}
