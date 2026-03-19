//! Notification channel configuration types.
//!
//! Contains [`TelegramConfig`], [`DiscordConfig`], [`SlackConfig`],
//! [`WebhookConfig`], and the [`NotificationsConfig`] aggregate.

use serde::{Deserialize, Serialize};

/// Configuration for Telegram bot notifications.
///
/// Enables trade alerts, error notifications, and daily P&L reports via Telegram.
/// Requires a bot token from @BotFather and the target chat ID.
///
/// ## Parameters
/// - `bot_token`: Telegram bot API token from @BotFather. Required.
/// - `chat_id`: Target chat/channel ID for messages. Required.
/// - `alert_on_trade`: Send notification for each trade. Default: true.
/// - `alert_on_error`: Send notification on errors. Default: true.
/// - `daily_report_hour_utc`: Hour (0-23 UTC) to send daily P&L report. Default: 0.
///
/// ## Example TOML
/// ```toml
/// [telegram]
/// bot_token = "${TELEGRAM_BOT_TOKEN}"
/// chat_id = -1001234567890
/// alert_on_trade = true
/// alert_on_error = true
/// daily_report_hour_utc = 8
/// ```
#[derive(Debug, Deserialize, Serialize)]
pub struct TelegramConfig {
    /// Telegram bot API token from @BotFather.
    /// Use environment variable interpolation: "${TELEGRAM_BOT_TOKEN}".
    pub bot_token: String,
    /// Chat ID to send messages to.
    /// Use @userinfobot or @getidsbot to find your chat ID.
    /// Negative IDs for groups/channels, positive for direct messages.
    pub chat_id: i64,
    /// Whether to send a notification for each executed trade.
    /// Default: true.
    #[serde(default = "default_true")]
    pub alert_on_trade: bool,
    /// Whether to send a notification when errors occur.
    /// Default: true.
    #[serde(default = "default_true")]
    pub alert_on_error: bool,
    /// Hour of day (0-23 UTC) to send daily P&L summary.
    /// Default: 0 (midnight UTC).
    #[serde(default = "default_report_hour")]
    pub daily_report_hour_utc: u8,
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn default_report_hour() -> u8 {
    0
}

/// Configuration for Discord webhook notifications.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DiscordConfig {
    /// Whether Discord notifications are active.
    #[serde(default)]
    pub enabled: bool,
    /// Discord webhook URL.
    pub webhook_url: Option<String>,
    /// Embed color for info alerts (decimal). Default: 3447003 (blue).
    #[serde(default = "default_discord_color_info")]
    pub color_info: u32,
    /// Embed color for warning alerts. Default: 16776960 (yellow).
    #[serde(default = "default_discord_color_warning")]
    pub color_warning: u32,
    /// Embed color for critical alerts. Default: 15158332 (red).
    #[serde(default = "default_discord_color_critical")]
    pub color_critical: u32,
    /// User/role ID to @mention on critical alerts.
    pub mention_on_critical: Option<String>,
    /// Bot username shown in Discord.
    #[serde(default = "default_discord_username")]
    pub username: String,
    /// Bot avatar URL.
    pub avatar_url: Option<String>,
}

fn default_discord_color_info() -> u32 {
    3447003 // Blue (#3498DB)
}

fn default_discord_color_warning() -> u32 {
    16776960 // Yellow (#FFFF00)
}

fn default_discord_color_critical() -> u32 {
    15158332 // Red (#E74C3C)
}

fn default_discord_username() -> String {
    "Flowpilot".into()
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            color_info: default_discord_color_info(),
            color_warning: default_discord_color_warning(),
            color_critical: default_discord_color_critical(),
            mention_on_critical: None,
            username: default_discord_username(),
            avatar_url: None,
        }
    }
}

/// Configuration for Slack webhook notifications.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SlackConfig {
    /// Whether Slack notifications are active.
    #[serde(default)]
    pub enabled: bool,
    /// Slack incoming webhook URL.
    pub webhook_url: Option<String>,
    /// Channel override (optional, webhook default used if not set).
    pub channel: Option<String>,
    /// Bot username shown in Slack.
    #[serde(default = "default_slack_username")]
    pub username: String,
    /// Emoji icon for the bot.
    #[serde(default = "default_slack_icon_emoji")]
    pub icon_emoji: String,
    /// Whether to use @channel on critical alerts.
    #[serde(default)]
    pub mention_channel_on_critical: bool,
}

fn default_slack_username() -> String {
    "Flowpilot".into()
}

fn default_slack_icon_emoji() -> String {
    ":chart_with_upwards_trend:".into()
}

impl Default for SlackConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            channel: None,
            username: default_slack_username(),
            icon_emoji: default_slack_icon_emoji(),
            mention_channel_on_critical: false,
        }
    }
}

/// Preset webhook formats for common integrations.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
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

/// Severity filter for webhook routing.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum WebhookSeverityFilter {
    /// Info level and above (default).
    #[default]
    Info,
    /// Warning level and critical severity.
    Warning,
    /// Critical severity only.
    Critical,
}

/// Configuration for generic webhook notifications.
#[derive(Debug, Clone, Deserialize, Serialize)]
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
    pub headers: std::collections::HashMap<String, String>,
    /// Custom JSON template for Custom preset.
    pub template: Option<String>,
    /// Minimum severity to trigger this webhook.
    #[serde(default)]
    pub min_severity: WebhookSeverityFilter,
    /// Source identifier for the alert.
    #[serde(default = "default_webhook_source")]
    pub source: String,
}

fn default_webhook_source() -> String {
    "flowpilot".into()
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            preset: WebhookPreset::Custom,
            routing_key: None,
            api_key: None,
            headers: std::collections::HashMap::new(),
            template: None,
            min_severity: WebhookSeverityFilter::Info,
            source: default_webhook_source(),
        }
    }
}

/// Configuration for all notification channels.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct NotificationsConfig {
    /// Discord webhook configuration.
    #[serde(default)]
    pub discord: DiscordConfig,
    /// Slack webhook configuration.
    #[serde(default)]
    pub slack: SlackConfig,
    /// Generic webhooks (PagerDuty, Datadog, custom).
    #[serde(default)]
    pub webhooks: Vec<WebhookConfig>,
}
