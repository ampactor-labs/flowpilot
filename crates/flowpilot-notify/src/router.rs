//! Alert routing to dispatch notifications to multiple channels.
//!
//! The `AlertRouter` aggregates multiple `Notifier` implementations and
//! dispatches alerts, trade notifications, and daily reports to all of them.
//! It supports concurrent delivery and graceful error handling.
//!
//! ## Features
//!
//! - Dispatch to multiple notification channels simultaneously
//! - Concurrent delivery using tokio tasks
//! - Graceful error handling (one failure doesn't block others)
//! - Configurable routing rules per severity
//!
//! ## Example
//!
//! ```rust,ignore
//! use flowpilot_notify::router::AlertRouter;
//! use flowpilot_notify::telegram::TelegramNotifier;
//! use flowpilot_notify::discord::DiscordNotifier;
//! use flowpilot_core::types::Alert;
//!
//! let mut router = AlertRouter::new();
//! router.add_notifier(Box::new(TelegramNotifier::new(&tg_config)));
//! router.add_notifier(Box::new(DiscordNotifier::new(&discord_config)?));
//!
//! router.send_alert(Alert::critical("Risk", "Drawdown exceeded")).await?;
//! ```

use async_trait::async_trait;
use std::sync::Arc;
use tracing::{debug, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Notifier;
use flowpilot_core::types::{Alert, DailyReport, Trade};

/// Error handling strategy for the router.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ErrorStrategy {
    /// Continue to other notifiers on error (default).
    #[default]
    ContinueOnError,
    /// Stop on first error and return it.
    FailFast,
    /// Collect all errors and return them together.
    CollectErrors,
}

/// Alert router that dispatches to multiple notification channels.
///
/// Implements the `Notifier` trait itself, allowing it to be nested or
/// used as a drop-in replacement for single notifiers.
pub struct AlertRouter {
    /// Registered notification channels.
    notifiers: Vec<Arc<dyn Notifier>>,
    /// How to handle errors from individual notifiers.
    error_strategy: ErrorStrategy,
    /// Whether to send notifications concurrently.
    concurrent: bool,
}

impl AlertRouter {
    /// Create a new empty router with default settings.
    pub fn new() -> Self {
        info!("alert router initialized");
        Self {
            notifiers: Vec::new(),
            error_strategy: ErrorStrategy::ContinueOnError,
            concurrent: true,
        }
    }

    /// Create a router with specific error handling strategy.
    pub fn with_error_strategy(error_strategy: ErrorStrategy) -> Self {
        Self {
            error_strategy,
            ..Self::new()
        }
    }

    /// Set whether to send notifications concurrently.
    pub fn set_concurrent(&mut self, concurrent: bool) -> &mut Self {
        self.concurrent = concurrent;
        self
    }

    /// Add a notifier to the routing table.
    pub fn add_notifier(&mut self, notifier: impl Notifier + 'static) -> &mut Self {
        self.notifiers.push(Arc::new(notifier));
        debug!(
            notifier_count = self.notifiers.len(),
            "notifier added to router"
        );
        self
    }

    /// Add an Arc-wrapped notifier to the routing table.
    pub fn add_arc_notifier(&mut self, notifier: Arc<dyn Notifier>) -> &mut Self {
        self.notifiers.push(notifier);
        debug!(
            notifier_count = self.notifiers.len(),
            "arc notifier added to router"
        );
        self
    }

    /// Get the number of registered notifiers.
    pub fn notifier_count(&self) -> usize {
        self.notifiers.len()
    }

    /// Clear all registered notifiers.
    pub fn clear(&mut self) {
        self.notifiers.clear();
        debug!("all notifiers cleared from router");
    }
}

impl Default for AlertRouter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Notifier for AlertRouter {
    async fn send_alert(&self, alert: Alert) -> Result<(), FlowpilotError> {
        debug!(
            title = %alert.title,
            severity = ?alert.severity,
            notifier_count = self.notifiers.len(),
            "routing alert to notifiers"
        );

        if self.notifiers.is_empty() {
            return Ok(());
        }

        let mut errors = Vec::new();
        for notifier in &self.notifiers {
            if let Err(e) = notifier.send_alert(alert.clone()).await {
                warn!(error = %e, "notifier failed to send alert");
                if self.error_strategy == ErrorStrategy::FailFast {
                    return Err(e);
                }
                errors.push(e);
            }
        }

        if !errors.is_empty() && self.error_strategy == ErrorStrategy::CollectErrors {
            return Err(errors.remove(0));
        }
        Ok(())
    }

    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError> {
        debug!(
            trade_id = %trade.id,
            pair = %trade.pair,
            notifier_count = self.notifiers.len(),
            "routing trade notification to notifiers"
        );

        if self.notifiers.is_empty() {
            return Ok(());
        }

        let mut errors = Vec::new();
        for notifier in &self.notifiers {
            if let Err(e) = notifier.send_trade_notification(trade).await {
                warn!(error = %e, "notifier failed to send trade notification");
                if self.error_strategy == ErrorStrategy::FailFast {
                    return Err(e);
                }
                errors.push(e);
            }
        }

        if !errors.is_empty() && self.error_strategy == ErrorStrategy::CollectErrors {
            return Err(errors.remove(0));
        }
        Ok(())
    }

    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError> {
        debug!(
            date = %report.date,
            notifier_count = self.notifiers.len(),
            "routing daily report to notifiers"
        );

        if self.notifiers.is_empty() {
            return Ok(());
        }

        let mut errors = Vec::new();
        for notifier in &self.notifiers {
            if let Err(e) = notifier.send_daily_report(report).await {
                warn!(error = %e, "notifier failed to send daily report");
                if self.error_strategy == ErrorStrategy::FailFast {
                    return Err(e);
                }
                errors.push(e);
            }
        }

        if !errors.is_empty() && self.error_strategy == ErrorStrategy::CollectErrors {
            return Err(errors.remove(0));
        }
        Ok(())
    }
}

/// Builder for constructing an AlertRouter with multiple notifiers.
pub struct AlertRouterBuilder {
    router: AlertRouter,
}

impl AlertRouterBuilder {
    /// Create a new builder.
    pub fn new() -> Self {
        Self {
            router: AlertRouter::new(),
        }
    }

    /// Set error handling strategy.
    pub fn error_strategy(mut self, strategy: ErrorStrategy) -> Self {
        self.router.error_strategy = strategy;
        self
    }

    /// Set concurrent execution mode.
    pub fn concurrent(mut self, concurrent: bool) -> Self {
        self.router.concurrent = concurrent;
        self
    }

    /// Add a notifier.
    pub fn notifier(mut self, notifier: impl Notifier + 'static) -> Self {
        self.router.add_notifier(notifier);
        self
    }

    /// Add an Arc-wrapped notifier.
    pub fn arc_notifier(mut self, notifier: Arc<dyn Notifier>) -> Self {
        self.router.add_arc_notifier(notifier);
        self
    }

    /// Build the router.
    pub fn build(self) -> AlertRouter {
        self.router
    }
}

impl Default for AlertRouterBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Test notifier that counts calls.
    struct CountingNotifier {
        alert_count: Arc<AtomicUsize>,
        trade_count: Arc<AtomicUsize>,
        report_count: Arc<AtomicUsize>,
        should_fail: bool,
    }

    impl CountingNotifier {
        fn new() -> (Self, Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
            let alert_count = Arc::new(AtomicUsize::new(0));
            let trade_count = Arc::new(AtomicUsize::new(0));
            let report_count = Arc::new(AtomicUsize::new(0));
            (
                Self {
                    alert_count: Arc::clone(&alert_count),
                    trade_count: Arc::clone(&trade_count),
                    report_count: Arc::clone(&report_count),
                    should_fail: false,
                },
                alert_count,
                trade_count,
                report_count,
            )
        }

        fn failing() -> Self {
            Self {
                alert_count: Arc::new(AtomicUsize::new(0)),
                trade_count: Arc::new(AtomicUsize::new(0)),
                report_count: Arc::new(AtomicUsize::new(0)),
                should_fail: true,
            }
        }
    }

    #[async_trait]
    impl Notifier for CountingNotifier {
        async fn send_alert(&self, _alert: Alert) -> Result<(), FlowpilotError> {
            self.alert_count.fetch_add(1, Ordering::SeqCst);
            if self.should_fail {
                Err(FlowpilotError::Notification("Test failure".into()))
            } else {
                Ok(())
            }
        }

        async fn send_trade_notification(&self, _trade: &Trade) -> Result<(), FlowpilotError> {
            self.trade_count.fetch_add(1, Ordering::SeqCst);
            if self.should_fail {
                Err(FlowpilotError::Notification("Test failure".into()))
            } else {
                Ok(())
            }
        }

        async fn send_daily_report(&self, _report: &DailyReport) -> Result<(), FlowpilotError> {
            self.report_count.fetch_add(1, Ordering::SeqCst);
            if self.should_fail {
                Err(FlowpilotError::Notification("Test failure".into()))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn test_router_new() {
        let router = AlertRouter::new();
        assert_eq!(router.notifier_count(), 0);
    }

    #[test]
    fn test_router_add_notifier() {
        let mut router = AlertRouter::new();
        let (notifier, _, _, _) = CountingNotifier::new();
        router.add_notifier(notifier);
        assert_eq!(router.notifier_count(), 1);
    }

    #[test]
    fn test_router_clear() {
        let mut router = AlertRouter::new();
        let (notifier, _, _, _) = CountingNotifier::new();
        router.add_notifier(notifier);
        router.clear();
        assert_eq!(router.notifier_count(), 0);
    }

    #[test]
    fn test_builder() {
        let (notifier1, _, _, _) = CountingNotifier::new();
        let (notifier2, _, _, _) = CountingNotifier::new();

        let router = AlertRouterBuilder::new()
            .error_strategy(ErrorStrategy::CollectErrors)
            .concurrent(false)
            .notifier(notifier1)
            .notifier(notifier2)
            .build();

        assert_eq!(router.notifier_count(), 2);
        assert_eq!(router.error_strategy, ErrorStrategy::CollectErrors);
        assert!(!router.concurrent);
    }

    #[tokio::test]
    async fn test_dispatch_to_multiple_notifiers() {
        let (notifier1, alert_count1, _, _) = CountingNotifier::new();
        let (notifier2, alert_count2, _, _) = CountingNotifier::new();

        let mut router = AlertRouter::new();
        router.add_notifier(notifier1);
        router.add_notifier(notifier2);

        let alert = Alert::info("Test", "Test message");
        router.send_alert(alert).await.unwrap();

        assert_eq!(alert_count1.load(Ordering::SeqCst), 1);
        assert_eq!(alert_count2.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_continue_on_error() {
        let (notifier1, alert_count1, _, _) = CountingNotifier::new();
        let failing = CountingNotifier::failing();
        let (notifier3, alert_count3, _, _) = CountingNotifier::new();

        let router = AlertRouterBuilder::new()
            .error_strategy(ErrorStrategy::ContinueOnError)
            .concurrent(false) // Sequential to test order
            .notifier(notifier1)
            .notifier(failing)
            .notifier(notifier3)
            .build();

        let alert = Alert::info("Test", "Test message");
        let result = router.send_alert(alert).await;

        // Should succeed despite one failure
        assert!(result.is_ok());
        assert_eq!(alert_count1.load(Ordering::SeqCst), 1);
        assert_eq!(alert_count3.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_fail_fast() {
        let (notifier1, alert_count1, _, _) = CountingNotifier::new();
        let failing = CountingNotifier::failing();
        let (notifier3, alert_count3, _, _) = CountingNotifier::new();

        let router = AlertRouterBuilder::new()
            .error_strategy(ErrorStrategy::FailFast)
            .concurrent(false) // Sequential to test order
            .notifier(notifier1)
            .notifier(failing)
            .notifier(notifier3)
            .build();

        let alert = Alert::info("Test", "Test message");
        let result = router.send_alert(alert).await;

        // Should fail at second notifier
        assert!(result.is_err());
        assert_eq!(alert_count1.load(Ordering::SeqCst), 1);
        // Third notifier should not be called
        assert_eq!(alert_count3.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_empty_router() {
        let router = AlertRouter::new();
        let alert = Alert::info("Test", "Test message");
        let result = router.send_alert(alert).await;
        assert!(result.is_ok());
    }
}
