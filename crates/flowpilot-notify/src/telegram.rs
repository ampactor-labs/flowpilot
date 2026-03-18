use async_trait::async_trait;
use teloxide::prelude::*;
use teloxide::types::{ChatId, ParseMode};
use tracing::{debug, error, info};

use flowpilot_core::config::TelegramConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Notifier;
use flowpilot_core::types::{Alert, DailyReport, Trade};

use crate::alert;

/// Telegram notification sender implementing the `Notifier` trait.
pub struct TelegramNotifier {
    bot: Bot,
    chat_id: ChatId,
    alert_on_trade: bool,
    alert_on_error: bool,
}

impl TelegramNotifier {
    /// Create a new TelegramNotifier from config.
    pub fn new(config: &TelegramConfig) -> Self {
        let bot = Bot::new(&config.bot_token);
        let chat_id = ChatId(config.chat_id);

        info!(
            chat_id = config.chat_id,
            alert_on_trade = config.alert_on_trade,
            "telegram notifier initialized"
        );

        Self {
            bot,
            chat_id,
            alert_on_trade: config.alert_on_trade,
            alert_on_error: config.alert_on_error,
        }
    }

    /// Send a raw text message to the configured chat.
    async fn send_message(&self, text: &str) -> Result<(), FlowpilotError> {
        self.bot
            .send_message(self.chat_id, text)
            .parse_mode(ParseMode::Html)
            .await
            .map_err(|e| FlowpilotError::Notification(e.to_string()))?;
        debug!("telegram message sent");
        Ok(())
    }

    /// Whether trade notifications are enabled.
    pub fn alert_on_trade(&self) -> bool {
        self.alert_on_trade
    }

    /// Whether error notifications are enabled.
    pub fn alert_on_error(&self) -> bool {
        self.alert_on_error
    }
}

#[async_trait]
impl Notifier for TelegramNotifier {
    async fn send_alert(&self, alert_msg: Alert) -> Result<(), FlowpilotError> {
        // Skip non-critical alerts if error notifications are disabled
        if !self.alert_on_error
            && matches!(
                alert_msg.severity,
                flowpilot_core::types::AlertSeverity::Warning
            )
        {
            debug!("skipping warning alert (alert_on_error disabled)");
            return Ok(());
        }

        let text = alert::format_alert(&alert_msg);
        if let Err(e) = self.send_message(&text).await {
            error!(error = %e, "failed to send alert via telegram");
            return Err(e);
        }
        Ok(())
    }

    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError> {
        if !self.alert_on_trade {
            debug!("skipping trade notification (alert_on_trade disabled)");
            return Ok(());
        }

        let text = alert::format_trade(trade);
        if let Err(e) = self.send_message(&text).await {
            error!(error = %e, "failed to send trade notification via telegram");
            return Err(e);
        }
        Ok(())
    }

    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError> {
        let text = alert::format_daily_report(report);
        if let Err(e) = self.send_message(&text).await {
            error!(error = %e, "failed to send daily report via telegram");
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notifier_config() {
        let config = TelegramConfig {
            bot_token: "test-token".into(),
            chat_id: 12345,
            alert_on_trade: true,
            alert_on_error: false,
            daily_report_hour_utc: 0,
        };
        let notifier = TelegramNotifier::new(&config);
        assert!(notifier.alert_on_trade());
        assert!(!notifier.alert_on_error());
        assert_eq!(notifier.chat_id, ChatId(12345));
    }

    #[test]
    fn test_notifier_disabled_trade_alerts() {
        let config = TelegramConfig {
            bot_token: "test-token".into(),
            chat_id: 12345,
            alert_on_trade: false,
            alert_on_error: true,
            daily_report_hour_utc: 0,
        };
        let notifier = TelegramNotifier::new(&config);
        assert!(!notifier.alert_on_trade());
    }
}
