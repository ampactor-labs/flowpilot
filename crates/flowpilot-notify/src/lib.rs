//! Notification services for flowpilot.
//!
//! This crate implements the [`Notifier`](flowpilot_core::traits::Notifier) trait for
//! sending alerts, trade notifications, and daily P&L reports via multiple channels:
//!
//! - **Telegram**: Bot API with formatted messages
//! - **Discord**: Webhooks with rich embeds and @mentions
//! - **Slack**: Block Kit formatting with attachments
//! - **Webhook**: Generic webhooks for PagerDuty, Datadog, and custom endpoints
//!
//! The [`AlertRouter`](router::AlertRouter) can aggregate multiple notifiers and
//! dispatch to all of them simultaneously.
//!
//! # Main Modules
//!
//! - [`telegram`]: Telegram bot API client and message sender
//! - [`discord`]: Discord webhook with rich embed formatting
//! - [`slack`]: Slack webhook with Block Kit formatting
//! - [`webhook`]: Generic webhook for PagerDuty, Datadog, custom endpoints
//! - [`router`]: Alert routing to dispatch to multiple channels
//! - [`alert`]: Alert formatting and severity levels
//! - [`retry`]: Retry configuration for transient failures
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_notify::{
//!     telegram::TelegramNotifier,
//!     discord::DiscordNotifier,
//!     slack::SlackNotifier,
//!     router::AlertRouter,
//! };
//! use flowpilot_core::{traits::Notifier, types::Alert};
//!
//! // Create individual notifiers
//! let telegram = TelegramNotifier::new(&telegram_config);
//! let discord = DiscordNotifier::new(&discord_config)?;
//! let slack = SlackNotifier::new(&slack_config)?;
//!
//! // Combine them with a router
//! let mut router = AlertRouter::new();
//! router.add_notifier(telegram);
//! router.add_notifier(discord);
//! router.add_notifier(slack);
//!
//! // Send alerts to all channels
//! router.send_alert(Alert::critical("Risk", "Drawdown exceeded")).await?;
//! ```

#![allow(missing_docs)]

pub mod alert;
pub mod discord;
pub mod retry;
pub mod router;
pub mod slack;
pub mod telegram;
pub mod webhook;

// Re-export main types for convenience
pub use discord::{DiscordConfig, DiscordNotifier};
pub use retry::RetryConfig;
pub use router::{AlertRouter, AlertRouterBuilder, ErrorStrategy};
pub use slack::{SlackConfig, SlackNotifier};
pub use telegram::TelegramNotifier;
pub use webhook::{GenericWebhook, WebhookConfig, WebhookPreset, WebhookSeverityFilter};
