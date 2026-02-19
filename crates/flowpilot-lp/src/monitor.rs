//! Position Monitor Loop - Background monitoring system for LP positions.
//!
//! This module provides a background task that periodically checks position status
//! and emits events when positions go out of range or meet alert thresholds.
//!
//! # Auto-Exit Support
//!
//! The monitor can optionally integrate with `ILAutoExitMonitor` to automatically
//! close positions when IL thresholds are breached. This requires:
//! - Enabling auto-exit in the configuration
//! - Providing a protocol client for executing transactions
//! - A wallet for signing transactions

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tokio::time::interval;
use tracing::{debug, error, info, warn};

use crate::alerts::{
    AutoExitConfig, AutoExitDecision, AutoExitReason, AutoExitResult, ILAlert, ILAlertConfig,
    ILAlertMonitor, ILAutoExitMonitor, PendingAutoExit,
};
use crate::orca::PositionReader;
use crate::types::{ILMetrics, PositionStatus, Protocol};

/// Events emitted by the position monitor.
#[derive(Debug, Clone)]
pub enum MonitorEvent {
    /// Position went out of range.
    OutOfRange {
        position_id: String,
        pool_address: String,
        current_tick: i32,
        tick_lower: i32,
        tick_upper: i32,
    },
    /// Position came back into range.
    BackInRange {
        position_id: String,
        pool_address: String,
    },
    /// IL alert triggered.
    ILAlert(ILAlert),
    /// Position status updated.
    StatusUpdate {
        position_id: String,
        old_status: PositionStatus,
        new_status: PositionStatus,
    },
    /// Fees were compounded back into the position.
    CompoundFees {
        position_id: String,
        fees_a: Decimal,
        fees_b: Decimal,
        liquidity_added: Decimal,
    },
    /// Monitor encountered an error for a position.
    PositionError { position_id: String, error: String },
    /// Monitor tick completed.
    TickComplete {
        positions_checked: usize,
        out_of_range_count: usize,
        duration_ms: u64,
    },
    /// Auto-exit is pending user confirmation.
    AutoExitPending {
        position_id: String,
        pool_name: String,
        protocol: Protocol,
        il_ratio: Decimal,
        net_pnl_pct: Decimal,
        reason: AutoExitReason,
        expires_at: chrono::DateTime<chrono::Utc>,
    },
    /// Auto-exit was executed successfully.
    AutoExitExecuted(AutoExitResult),
    /// Auto-exit failed.
    AutoExitFailed { position_id: String, error: String },
    /// Auto-exit confirmation expired.
    AutoExitExpired {
        position_id: String,
        pool_name: String,
    },
}

/// Configuration for the position monitor.
#[derive(Debug, Clone)]
pub struct MonitorConfig {
    /// Interval between position checks (in seconds).
    pub check_interval_secs: u64,
    /// IL alert configuration.
    pub alert_config: ILAlertConfig,
    /// Auto-exit configuration (disabled by default).
    pub auto_exit_config: AutoExitConfig,
    /// Maximum number of positions to check per tick.
    pub max_positions_per_tick: usize,
    /// Whether to continue on individual position errors.
    pub continue_on_error: bool,
    /// Owner wallet address to monitor positions for.
    pub owner: String,
}

impl MonitorConfig {
    /// Create a new monitor config for a specific owner.
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            check_interval_secs: 60,
            alert_config: ILAlertConfig::default(),
            auto_exit_config: AutoExitConfig::disabled(),
            max_positions_per_tick: 100,
            continue_on_error: true,
            owner: owner.into(),
        }
    }

    /// Create config with a custom check interval.
    pub fn with_interval(mut self, check_interval_secs: u64) -> Self {
        self.check_interval_secs = check_interval_secs;
        self
    }

    /// Set custom alert configuration.
    pub fn with_alert_config(mut self, alert_config: ILAlertConfig) -> Self {
        self.alert_config = alert_config;
        self
    }

    /// Set auto-exit configuration.
    pub fn with_auto_exit_config(mut self, auto_exit_config: AutoExitConfig) -> Self {
        self.auto_exit_config = auto_exit_config;
        self
    }
}

/// Rolling buffer of timestamped prices for volatility estimation.
///
/// Maintains a fixed-duration window of price observations.
/// Computes realized volatility as the standard deviation of hourly log-returns.
#[derive(Debug, Clone)]
pub struct PriceRingBuffer {
    entries: VecDeque<(DateTime<Utc>, Decimal)>,
    max_hours: u32,
}

impl PriceRingBuffer {
    /// Create a new buffer that retains `max_hours` of price history.
    pub fn new(max_hours: u32) -> Self {
        Self {
            entries: VecDeque::new(),
            max_hours,
        }
    }

    /// Record a price observation.
    pub fn push(&mut self, ts: DateTime<Utc>, price: Decimal) {
        self.entries.push_back((ts, price));
        self.evict_old(ts);
    }

    /// Compute realized daily volatility (annualised-to-daily stddev of hourly returns).
    ///
    /// Returns `None` if fewer than 2 hourly samples are available.
    pub fn realized_vol(&self) -> Option<Decimal> {
        // Build hourly return series by bucketing observations
        if self.entries.len() < 2 {
            return None;
        }

        let first_ts = self.entries.front()?.0;
        let last_ts = self.entries.back()?.0;
        let span_hours = (last_ts - first_ts).num_minutes() as f64 / 60.0;
        if span_hours < 1.0 {
            return None;
        }

        // Sample one price per hour-boundary by taking the last observation in each hour
        let mut hourly_prices: Vec<Decimal> = Vec::new();
        let mut current_hour = first_ts;
        let one_hour = chrono::Duration::hours(1);

        for &(ts, price) in &self.entries {
            while ts >= current_hour + one_hour {
                // We've passed an hour boundary — record the last known price
                if let Some(&last_price) = hourly_prices.last().or(Some(&price)) {
                    let _ = last_price; // placeholder; actual push below
                }
                current_hour += one_hour;
            }
            // Replace or set the current hour's price (last observation wins)
            if (hourly_prices.is_empty() || ts >= current_hour) && ts < current_hour + one_hour {
                if hourly_prices.is_empty() {
                    hourly_prices.push(price);
                } else {
                    *hourly_prices.last_mut().unwrap() = price;
                }
            }
            // If we just crossed into a new hour bucket, start a new entry
            if ts >= current_hour + one_hour {
                hourly_prices.push(price);
                current_hour += one_hour;
            }
        }

        if hourly_prices.len() < 2 {
            return None;
        }

        // Compute log-returns and their variance
        let mut returns: Vec<f64> = Vec::with_capacity(hourly_prices.len() - 1);
        for window in hourly_prices.windows(2) {
            let p0: f64 = window[0].to_string().parse().ok()?;
            let p1: f64 = window[1].to_string().parse().ok()?;
            if p0 <= 0.0 {
                continue;
            }
            returns.push((p1 / p0).ln());
        }

        if returns.len() < 2 {
            return None;
        }

        let n = returns.len() as f64;
        let mean = returns.iter().sum::<f64>() / n;
        let variance = returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0);
        let hourly_vol = variance.sqrt();

        // Scale hourly vol to daily: * sqrt(24)
        let daily_vol = hourly_vol * 24.0_f64.sqrt();

        Decimal::from_str_exact(&format!("{daily_vol:.8}")).ok()
    }

    /// Number of observations currently stored.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn evict_old(&mut self, now: DateTime<Utc>) {
        let cutoff = now - chrono::Duration::hours(self.max_hours as i64);
        while let Some(&(ts, _)) = self.entries.front() {
            if ts < cutoff {
                self.entries.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Tracks when a position first went out of range.
#[derive(Debug, Clone, Default)]
struct OutOfRangeTracker {
    /// Maps position_id -> timestamp when it first went OOR (None if in range).
    since: std::collections::HashMap<String, Option<DateTime<Utc>>>,
}

impl OutOfRangeTracker {
    fn update(&mut self, position_id: &str, in_range: bool) {
        let entry = self.since.entry(position_id.to_string()).or_insert(None);
        if in_range {
            *entry = None;
        } else if entry.is_none() {
            *entry = Some(Utc::now());
        }
    }

    fn duration_secs(&self, position_id: &str) -> u64 {
        self.since
            .get(position_id)
            .and_then(|opt| opt.map(|since| (Utc::now() - since).num_seconds().max(0) as u64))
            .unwrap_or(0)
    }

    fn clear(&mut self, position_id: &str) {
        self.since.remove(position_id);
    }
}

/// Position monitor state tracking.
struct MonitorState {
    /// Last known in-range status per position.
    last_in_range: std::collections::HashMap<String, bool>,
    /// Last known status per position.
    last_status: std::collections::HashMap<String, PositionStatus>,
    /// Price history for volatility computation.
    price_buffer: PriceRingBuffer,
    /// Out-of-range duration tracking per position.
    oor_tracker: OutOfRangeTracker,
}

impl MonitorState {
    fn new() -> Self {
        Self {
            last_in_range: std::collections::HashMap::new(),
            last_status: std::collections::HashMap::new(),
            price_buffer: PriceRingBuffer::new(24),
            oor_tracker: OutOfRangeTracker::default(),
        }
    }

    /// Check if range status changed, returns Some(new_in_range) if changed.
    fn check_range_change(&mut self, position_id: &str, in_range: bool) -> Option<bool> {
        let last = self.last_in_range.get(position_id).copied();
        self.last_in_range.insert(position_id.to_string(), in_range);

        match last {
            Some(was_in_range) if was_in_range != in_range => Some(in_range),
            None => None, // First time seeing this position
            _ => None,    // No change
        }
    }

    /// Check if status changed, returns Some((old, new)) if changed.
    fn check_status_change(
        &mut self,
        position_id: &str,
        new_status: PositionStatus,
    ) -> Option<(PositionStatus, PositionStatus)> {
        let last = self.last_status.get(position_id).copied();
        self.last_status.insert(position_id.to_string(), new_status);

        match last {
            Some(old_status) if old_status != new_status => Some((old_status, new_status)),
            None => None, // First time seeing this position
            _ => None,    // No change
        }
    }

    /// Clear state for a position (e.g., when closed).
    fn clear_position(&mut self, position_id: &str) {
        self.last_in_range.remove(position_id);
        self.last_status.remove(position_id);
        self.oor_tracker.clear(position_id);
    }
}

/// Position monitor that runs as a background task.
///
/// Fetches positions directly from the chain via the PositionReader trait,
/// checks their status, and emits events when positions go out of range
/// or meet alert thresholds.
///
/// When auto-exit is enabled, the monitor will also evaluate positions for
/// automatic exit when IL thresholds are breached.
pub struct PositionMonitor<R: PositionReader> {
    config: MonitorConfig,
    reader: Arc<R>,
    alert_monitor: ILAlertMonitor,
    auto_exit_monitor: Option<ILAutoExitMonitor>,
    state: MonitorState,
}

impl<R: PositionReader + 'static> PositionMonitor<R> {
    /// Create a new position monitor.
    pub fn new(config: MonitorConfig, reader: Arc<R>) -> Self {
        let alert_monitor = ILAlertMonitor::new(config.alert_config.clone());

        // Create auto-exit monitor if enabled
        let auto_exit_monitor = if config.auto_exit_config.enabled {
            match ILAutoExitMonitor::new(
                config.alert_config.clone(),
                config.auto_exit_config.clone(),
            ) {
                Ok(monitor) => {
                    info!("auto-exit monitor enabled");
                    Some(monitor)
                }
                Err(e) => {
                    error!(error = %e, "failed to create auto-exit monitor, auto-exit disabled");
                    None
                }
            }
        } else {
            None
        };

        Self {
            config,
            reader,
            alert_monitor,
            auto_exit_monitor,
            state: MonitorState::new(),
        }
    }

    /// Run the monitor loop, sending events to the provided channel.
    ///
    /// This method runs indefinitely until the receiver is dropped or
    /// a shutdown signal is received.
    pub async fn run(mut self, event_tx: mpsc::Sender<MonitorEvent>) {
        let mut ticker = interval(Duration::from_secs(self.config.check_interval_secs));

        info!(
            interval_secs = self.config.check_interval_secs,
            owner = %self.config.owner,
            "starting position monitor loop"
        );

        loop {
            ticker.tick().await;

            let start = std::time::Instant::now();
            let result = self.check_all_positions(&event_tx).await;
            let duration_ms = start.elapsed().as_millis() as u64;

            match result {
                Ok((checked, out_of_range)) => {
                    debug!(checked, out_of_range, duration_ms, "monitor tick complete");

                    let _ = event_tx
                        .send(MonitorEvent::TickComplete {
                            positions_checked: checked,
                            out_of_range_count: out_of_range,
                            duration_ms,
                        })
                        .await;
                }
                Err(e) => {
                    error!(error = %e, "monitor tick failed");
                }
            }
        }
    }

    /// Run a single check iteration (useful for testing).
    pub async fn check_once(
        &mut self,
        event_tx: &mpsc::Sender<MonitorEvent>,
    ) -> Result<(usize, usize), String> {
        self.check_all_positions(event_tx).await
    }

    /// Check all active positions and emit events.
    async fn check_all_positions(
        &mut self,
        event_tx: &mpsc::Sender<MonitorEvent>,
    ) -> Result<(usize, usize), String> {
        // Get active positions from chain via the reader
        let positions = self
            .reader
            .get_positions_for_wallet(&self.config.owner)
            .await
            .map_err(|e| format!("failed to get positions for wallet: {e}"))?;

        let total = positions.len().min(self.config.max_positions_per_tick);
        let mut checked = 0;
        let mut out_of_range = 0;

        for position in positions
            .into_iter()
            .take(self.config.max_positions_per_tick)
        {
            match self.check_position(&position.id, event_tx).await {
                Ok(in_range) => {
                    checked += 1;
                    if !in_range {
                        out_of_range += 1;
                    }
                }
                Err(e) => {
                    warn!(position_id = %position.id, error = %e, "failed to check position");

                    let _ = event_tx
                        .send(MonitorEvent::PositionError {
                            position_id: position.id.clone(),
                            error: e.to_string(),
                        })
                        .await;

                    if !self.config.continue_on_error {
                        return Err(e);
                    }
                }
            }
        }

        debug!(
            total,
            checked, out_of_range, "position check iteration complete"
        );

        Ok((checked, out_of_range))
    }

    /// Check a single position and emit events.
    async fn check_position(
        &mut self,
        position_id: &str,
        event_tx: &mpsc::Sender<MonitorEvent>,
    ) -> Result<bool, String> {
        // Fetch current position state from chain
        let position = self
            .reader
            .get_position(position_id)
            .await
            .map_err(|e| format!("failed to fetch position: {e}"))?;

        // Fetch pool state
        let pool = self
            .reader
            .get_pool_state(&position.pool_address)
            .await
            .map_err(|e| format!("failed to fetch pool state: {e}"))?;

        // Record price observation for volatility computation
        self.state.price_buffer.push(Utc::now(), pool.current_price);

        // Check if position is in range
        let in_range = position.is_in_range(pool.current_tick);

        // Track out-of-range duration
        self.state.oor_tracker.update(position_id, in_range);

        // Check for range status change
        if let Some(now_in_range) = self.state.check_range_change(position_id, in_range) {
            if now_in_range {
                info!(position_id = %position_id, "position back in range");
                let _ = event_tx
                    .send(MonitorEvent::BackInRange {
                        position_id: position_id.to_string(),
                        pool_address: position.pool_address.clone(),
                    })
                    .await;
            } else {
                warn!(
                    position_id = %position_id,
                    current_tick = pool.current_tick,
                    tick_lower = position.tick_lower,
                    tick_upper = position.tick_upper,
                    "position went out of range"
                );
                let _ = event_tx
                    .send(MonitorEvent::OutOfRange {
                        position_id: position_id.to_string(),
                        pool_address: position.pool_address.clone(),
                        current_tick: pool.current_tick,
                        tick_lower: position.tick_lower,
                        tick_upper: position.tick_upper,
                    })
                    .await;
            }
        }

        // Check for status change
        if let Some((old_status, new_status)) =
            self.state.check_status_change(position_id, position.status)
        {
            info!(
                position_id = %position_id,
                old = ?old_status,
                new = ?new_status,
                "position status changed"
            );
            let _ = event_tx
                .send(MonitorEvent::StatusUpdate {
                    position_id: position_id.to_string(),
                    old_status,
                    new_status,
                })
                .await;
        }

        // Calculate IL metrics
        let metrics = ILMetrics::calculate(&position, pool.current_price, in_range);

        // Evaluate position for alerts
        let alerts = self
            .alert_monitor
            .evaluate_position(&position, &pool, &metrics);

        for alert in alerts {
            info!(
                position_id = %position_id,
                alert_type = ?alert.alert_type,
                "IL alert triggered"
            );
            let _ = event_tx.send(MonitorEvent::ILAlert(alert)).await;
        }

        // Check for auto-exit if enabled
        self.check_auto_exit(&position, &pool, &metrics, event_tx)
            .await;

        Ok(in_range)
    }

    /// Check if a position should trigger auto-exit and emit appropriate events.
    async fn check_auto_exit(
        &mut self,
        position: &crate::types::LPPosition,
        pool: &crate::types::PoolInfo,
        metrics: &ILMetrics,
        event_tx: &mpsc::Sender<MonitorEvent>,
    ) {
        let Some(auto_exit_monitor) = &mut self.auto_exit_monitor else {
            return;
        };

        // First, clean up any expired pending confirmations
        let expired = auto_exit_monitor
            .get_all_pending_confirmations()
            .iter()
            .filter(|p| chrono::Utc::now() > p.expires_at)
            .map(|p| (p.position_id.clone(), p.pool_name.clone()))
            .collect::<Vec<_>>();

        for (pos_id, pool_name) in expired {
            auto_exit_monitor.cleanup_expired_confirmations();
            let _ = event_tx
                .send(MonitorEvent::AutoExitExpired {
                    position_id: pos_id,
                    pool_name,
                })
                .await;
        }

        // Evaluate the position for auto-exit
        let decision = auto_exit_monitor.evaluate_auto_exit(position, pool, metrics);

        match decision {
            AutoExitDecision::NoAction => {
                // Nothing to do
            }
            AutoExitDecision::PendingConfirmation {
                position_id,
                pool_name,
                il_ratio,
                net_pnl_pct,
                reason,
            } => {
                // Get the pending confirmation details
                if let Some(pending) = auto_exit_monitor.get_pending_confirmation(&position_id) {
                    info!(
                        position_id = %position_id,
                        pool_name = %pool_name,
                        reason = ?reason,
                        expires_at = %pending.expires_at,
                        "auto-exit pending confirmation"
                    );

                    let _ = event_tx
                        .send(MonitorEvent::AutoExitPending {
                            position_id,
                            pool_name,
                            protocol: pool.protocol,
                            il_ratio,
                            net_pnl_pct,
                            reason,
                            expires_at: pending.expires_at,
                        })
                        .await;
                }
            }
            AutoExitDecision::ExecuteExit {
                position_id,
                pool_name,
                il_ratio,
                net_pnl_pct,
                reason,
            } => {
                // Auto-exit should execute immediately (no confirmation required)
                // Note: Actual execution requires a protocol client and wallet,
                // which should be handled by the caller who receives the event.
                warn!(
                    position_id = %position_id,
                    pool_name = %pool_name,
                    il_ratio = %il_ratio,
                    net_pnl_pct = %net_pnl_pct,
                    reason = ?reason,
                    "AUTO-EXIT TRIGGERED - immediate execution requested"
                );

                // Record that we've initiated the exit (for cooldown tracking)
                auto_exit_monitor.record_exit_executed(&position_id);

                // Emit event - the actual transaction execution is handled by the
                // system that receives this event, as we need signing capability.
                let result = AutoExitResult {
                    position_id: position_id.clone(),
                    pool_name,
                    protocol: pool.protocol,
                    final_il_ratio: il_ratio,
                    final_net_pnl_pct: net_pnl_pct,
                    token_a_withdrawn: position.token_a_amount,
                    token_b_withdrawn: position.token_b_amount,
                    fees_a_collected: position.fees_a_unclaimed,
                    fees_b_collected: position.fees_b_unclaimed,
                    transaction_signature: None, // Will be filled in by executor
                    exited_at: chrono::Utc::now(),
                    reason,
                };

                let _ = event_tx.send(MonitorEvent::AutoExitExecuted(result)).await;
            }
            AutoExitDecision::Blocked {
                position_id,
                reason,
            } => {
                debug!(
                    position_id = %position_id,
                    reason = %reason,
                    "auto-exit blocked"
                );
            }
        }
    }

    /// Confirm a pending auto-exit and return the confirmation details.
    ///
    /// This should be called when the user confirms an auto-exit via Telegram.
    /// Returns the pending exit info if confirmation was valid.
    pub fn confirm_auto_exit(&mut self, position_id: &str) -> Result<PendingAutoExit, String> {
        let auto_exit_monitor = self
            .auto_exit_monitor
            .as_mut()
            .ok_or_else(|| "auto-exit not enabled".to_string())?;

        auto_exit_monitor
            .confirm_auto_exit(position_id)
            .map_err(|e| e.to_string())
    }

    /// Reject a pending auto-exit.
    ///
    /// This should be called when the user rejects an auto-exit via Telegram.
    pub fn reject_auto_exit(&mut self, position_id: &str) -> Result<(), String> {
        let auto_exit_monitor = self
            .auto_exit_monitor
            .as_mut()
            .ok_or_else(|| "auto-exit not enabled".to_string())?;

        auto_exit_monitor
            .reject_auto_exit(position_id)
            .map_err(|e| e.to_string())
    }

    /// Get a pending auto-exit confirmation by position ID.
    pub fn get_pending_auto_exit(&self, position_id: &str) -> Option<&PendingAutoExit> {
        self.auto_exit_monitor
            .as_ref()
            .and_then(|m| m.get_pending_confirmation(position_id))
    }

    /// Get all pending auto-exit confirmations.
    pub fn get_all_pending_auto_exits(&self) -> Vec<&PendingAutoExit> {
        self.auto_exit_monitor
            .as_ref()
            .map(|m| m.get_all_pending_confirmations())
            .unwrap_or_default()
    }

    /// Check if auto-exit is enabled.
    pub fn is_auto_exit_enabled(&self) -> bool {
        self.auto_exit_monitor
            .as_ref()
            .is_some_and(|m| m.is_auto_exit_enabled())
    }

    /// Notify the monitor that a position was closed.
    pub fn position_closed(&mut self, position_id: &str) {
        self.state.clear_position(position_id);
        self.alert_monitor.position_closed(position_id);
        if let Some(auto_exit_monitor) = &mut self.auto_exit_monitor {
            auto_exit_monitor.position_closed(position_id);
        }
        debug!(position_id = %position_id, "cleared monitor state for closed position");
    }

    /// Get the current configuration.
    pub fn config(&self) -> &MonitorConfig {
        &self.config
    }

    /// Get the realized 24h volatility from accumulated price observations.
    pub fn realized_vol_24h(&self) -> Option<Decimal> {
        self.state.price_buffer.realized_vol()
    }

    /// Get how long a position has been continuously out of range (seconds).
    pub fn time_out_of_range_secs(&self, position_id: &str) -> u64 {
        self.state.oor_tracker.duration_secs(position_id)
    }

    /// Get a reference to the price ring buffer.
    pub fn price_buffer(&self) -> &PriceRingBuffer {
        &self.state.price_buffer
    }

    /// Get a mutable reference to the auto-exit monitor (if enabled).
    pub fn auto_exit_monitor_mut(&mut self) -> Option<&mut ILAutoExitMonitor> {
        self.auto_exit_monitor.as_mut()
    }
}

/// Spawn the position monitor as a background task.
///
/// Returns a channel receiver for monitor events.
///
/// Note: The reader must implement Send + Sync for use with tokio::spawn.
pub fn spawn_monitor<R>(config: MonitorConfig, reader: Arc<R>) -> mpsc::Receiver<MonitorEvent>
where
    R: PositionReader + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel(100);
    let monitor = PositionMonitor::new(config, reader);

    tokio::spawn(async move {
        monitor.run(tx).await;
    });

    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orca::OrcaResult;
    use crate::types::{LPPosition, PoolInfo, Protocol};
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn make_test_position(id: &str, tick_lower: i32, tick_upper: i32) -> LPPosition {
        LPPosition {
            id: id.to_string(),
            protocol: Protocol::Orca,
            pool_address: "pool123".to_string(),
            owner: "owner123".to_string(),
            status: PositionStatus::Active,
            tick_lower,
            tick_upper,
            price_lower: dec!(100),
            price_upper: dec!(200),
            liquidity: dec!(1000),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1500),
            fees_a_unclaimed: dec!(0.5),
            fees_b_unclaimed: dec!(75),
            fees_a_total: dec!(1),
            fees_b_total: dec!(150),
            token_a_deposited: dec!(10),
            token_b_deposited: dec!(1500),
            entry_price: dec!(150),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn make_test_pool(current_tick: i32) -> PoolInfo {
        PoolInfo {
            address: "pool123".to_string(),
            protocol: Protocol::Orca,
            token_a_mint: "mint_a".to_string(),
            token_b_mint: "mint_b".to_string(),
            token_a_symbol: "SOL".to_string(),
            token_b_symbol: "USDC".to_string(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price: dec!(150),
            current_tick,
            tick_spacing: 64,
            fee_rate_bps: 30,
            tvl_usd: None,
            volume_24h_usd: None,
            fetched_at: Utc::now(),
        }
    }

    /// A mock position reader for testing.
    pub struct MockPositionReader {
        positions: std::sync::Mutex<std::collections::HashMap<String, (LPPosition, PoolInfo)>>,
    }

    impl MockPositionReader {
        pub fn new() -> Self {
            Self {
                positions: std::sync::Mutex::new(std::collections::HashMap::new()),
            }
        }

        pub fn add_position(&self, position: LPPosition, pool: PoolInfo) {
            let mut positions = self.positions.lock().unwrap();
            positions.insert(position.id.clone(), (position, pool));
        }

        pub fn update_pool_tick(&self, pool_address: &str, new_tick: i32) {
            let mut positions = self.positions.lock().unwrap();
            for (_, pool) in positions.values_mut() {
                if pool.address == pool_address {
                    pool.current_tick = new_tick;
                }
            }
        }
    }

    #[async_trait::async_trait]
    impl PositionReader for MockPositionReader {
        async fn get_position(&self, position_address: &str) -> OrcaResult<LPPosition> {
            let positions = self.positions.lock().unwrap();
            positions
                .get(position_address)
                .map(|(p, _)| p.clone())
                .ok_or_else(|| {
                    crate::orca::OrcaError::PositionNotFound(position_address.to_string())
                })
        }

        async fn get_positions_for_wallet(&self, _wallet: &str) -> OrcaResult<Vec<LPPosition>> {
            let positions = self.positions.lock().unwrap();
            Ok(positions.values().map(|(p, _)| p.clone()).collect())
        }

        async fn get_pool_state(&self, pool_address: &str) -> OrcaResult<PoolInfo> {
            let positions = self.positions.lock().unwrap();
            for (_, pool) in positions.values() {
                if pool.address == pool_address {
                    return Ok(pool.clone());
                }
            }
            Err(crate::orca::OrcaError::PoolNotFound(
                pool_address.to_string(),
            ))
        }
    }

    #[test]
    fn test_monitor_config_new() {
        let config = MonitorConfig::new("owner123");
        assert_eq!(config.check_interval_secs, 60);
        assert_eq!(config.max_positions_per_tick, 100);
        assert!(config.continue_on_error);
        assert_eq!(config.owner, "owner123");
    }

    #[test]
    fn test_monitor_config_with_interval() {
        let config = MonitorConfig::new("owner123").with_interval(30);
        assert_eq!(config.check_interval_secs, 30);
    }

    #[test]
    fn test_monitor_state_range_change() {
        let mut state = MonitorState::new();

        // First time - no change
        assert!(state.check_range_change("pos1", true).is_none());

        // Same state - no change
        assert!(state.check_range_change("pos1", true).is_none());

        // Changed to out of range
        assert_eq!(state.check_range_change("pos1", false), Some(false));

        // Changed back to in range
        assert_eq!(state.check_range_change("pos1", true), Some(true));
    }

    #[test]
    fn test_monitor_state_status_change() {
        let mut state = MonitorState::new();

        // First time - no change
        assert!(
            state
                .check_status_change("pos1", PositionStatus::Active)
                .is_none()
        );

        // Same status - no change
        assert!(
            state
                .check_status_change("pos1", PositionStatus::Active)
                .is_none()
        );

        // Status changed
        let change = state.check_status_change("pos1", PositionStatus::OutOfRange);
        assert_eq!(
            change,
            Some((PositionStatus::Active, PositionStatus::OutOfRange))
        );
    }

    #[test]
    fn test_monitor_state_clear_position() {
        let mut state = MonitorState::new();

        state.check_range_change("pos1", true);
        state.check_status_change("pos1", PositionStatus::Active);

        state.clear_position("pos1");

        // After clearing, first check should return None again
        assert!(state.check_range_change("pos1", true).is_none());
        assert!(
            state
                .check_status_change("pos1", PositionStatus::Active)
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_mock_position_reader() {
        let reader = MockPositionReader::new();
        let position = make_test_position("pos1", -1000, 1000);
        let pool = make_test_pool(0);

        reader.add_position(position.clone(), pool.clone());

        let fetched = reader.get_position("pos1").await.unwrap();
        assert_eq!(fetched.id, "pos1");

        let fetched_pool = reader.get_pool_state("pool123").await.unwrap();
        assert_eq!(fetched_pool.current_tick, 0);
    }

    #[tokio::test]
    async fn test_mock_position_reader_update_tick() {
        let reader = MockPositionReader::new();
        let position = make_test_position("pos1", -1000, 1000);
        let pool = make_test_pool(0);

        reader.add_position(position, pool);
        reader.update_pool_tick("pool123", 500);

        let fetched_pool = reader.get_pool_state("pool123").await.unwrap();
        assert_eq!(fetched_pool.current_tick, 500);
    }

    #[tokio::test]
    async fn test_position_monitor_check_once() {
        let reader = Arc::new(MockPositionReader::new());
        let position = make_test_position("pos1", -1000, 1000);
        let pool = make_test_pool(0); // In range

        reader.add_position(position, pool);

        let config = MonitorConfig::new("owner123");
        let mut monitor = PositionMonitor::new(config, reader);

        let (tx, _rx) = mpsc::channel(10);
        let (checked, out_of_range) = monitor.check_once(&tx).await.unwrap();

        assert_eq!(checked, 1);
        assert_eq!(out_of_range, 0);

        // Should receive a TickComplete event eventually
        // (check_once doesn't send TickComplete, that's only in run())
    }

    #[tokio::test]
    async fn test_position_monitor_out_of_range_event() {
        let reader = Arc::new(MockPositionReader::new());
        let position = make_test_position("pos1", -1000, 1000);
        let pool = make_test_pool(0); // In range initially

        reader.add_position(position, pool);

        let config = MonitorConfig::new("owner123");
        let mut monitor = PositionMonitor::new(config, reader.clone());

        let (tx, mut rx) = mpsc::channel(10);

        // First check - establishes baseline
        let _ = monitor.check_once(&tx).await;

        // Move pool tick out of range
        reader.update_pool_tick("pool123", 2000);

        // Second check - should emit OutOfRange event
        let _ = monitor.check_once(&tx).await;

        // Check for OutOfRange event
        let event = rx.try_recv().unwrap();
        match event {
            MonitorEvent::OutOfRange {
                position_id,
                current_tick,
                ..
            } => {
                assert_eq!(position_id, "pos1");
                assert_eq!(current_tick, 2000);
            }
            other => panic!("unexpected event: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_position_monitor_back_in_range_event() {
        let reader = Arc::new(MockPositionReader::new());
        let position = make_test_position("pos1", -1000, 1000);
        let pool = make_test_pool(2000); // Start out of range

        reader.add_position(position, pool);

        let config = MonitorConfig::new("owner123");
        let mut monitor = PositionMonitor::new(config, reader.clone());

        let (tx, mut rx) = mpsc::channel(10);

        // First check - establishes baseline (out of range)
        let _ = monitor.check_once(&tx).await;

        // Move pool tick back in range
        reader.update_pool_tick("pool123", 0);

        // Second check - should emit BackInRange event
        let _ = monitor.check_once(&tx).await;

        // Check for BackInRange event
        let event = rx.try_recv().unwrap();
        match event {
            MonitorEvent::BackInRange { position_id, .. } => {
                assert_eq!(position_id, "pos1");
            }
            other => panic!("unexpected event: {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_monitor_event_types() {
        // Test that all event types can be created
        let out_of_range = MonitorEvent::OutOfRange {
            position_id: "pos1".to_string(),
            pool_address: "pool1".to_string(),
            current_tick: 2000,
            tick_lower: -1000,
            tick_upper: 1000,
        };

        let back_in_range = MonitorEvent::BackInRange {
            position_id: "pos1".to_string(),
            pool_address: "pool1".to_string(),
        };

        let status_update = MonitorEvent::StatusUpdate {
            position_id: "pos1".to_string(),
            old_status: PositionStatus::Active,
            new_status: PositionStatus::OutOfRange,
        };

        let position_error = MonitorEvent::PositionError {
            position_id: "pos1".to_string(),
            error: "test error".to_string(),
        };

        let tick_complete = MonitorEvent::TickComplete {
            positions_checked: 5,
            out_of_range_count: 1,
            duration_ms: 100,
        };

        // Verify Debug trait works
        assert!(format!("{:?}", out_of_range).contains("OutOfRange"));
        assert!(format!("{:?}", back_in_range).contains("BackInRange"));
        assert!(format!("{:?}", status_update).contains("StatusUpdate"));
        assert!(format!("{:?}", position_error).contains("PositionError"));
        assert!(format!("{:?}", tick_complete).contains("TickComplete"));
    }

    #[test]
    fn test_position_closed_clears_state() {
        let reader = Arc::new(MockPositionReader::new());
        let config = MonitorConfig::new("owner123");
        let mut monitor = PositionMonitor::new(config, reader);

        // Set up some state
        monitor.state.check_range_change("pos1", true);
        monitor
            .state
            .check_status_change("pos1", PositionStatus::Active);

        // Close position
        monitor.position_closed("pos1");

        // State should be cleared
        assert!(monitor.state.check_range_change("pos1", true).is_none());
    }

    // =========================================================================
    // Auto-exit integration tests
    // =========================================================================

    #[test]
    fn test_monitor_config_with_auto_exit() {
        let auto_exit_config = AutoExitConfig::conservative();
        let config = MonitorConfig::new("owner123").with_auto_exit_config(auto_exit_config.clone());

        assert!(config.auto_exit_config.enabled);
        assert_eq!(
            config.auto_exit_config.il_exit_threshold,
            auto_exit_config.il_exit_threshold
        );
    }

    #[test]
    fn test_monitor_auto_exit_disabled_by_default() {
        let reader = Arc::new(MockPositionReader::new());
        let config = MonitorConfig::new("owner123");
        let monitor = PositionMonitor::new(config, reader);

        assert!(!monitor.is_auto_exit_enabled());
        assert!(monitor.get_all_pending_auto_exits().is_empty());
    }

    #[test]
    fn test_monitor_auto_exit_enabled() {
        let reader = Arc::new(MockPositionReader::new());
        let auto_exit_config = AutoExitConfig::conservative();
        let config = MonitorConfig::new("owner123").with_auto_exit_config(auto_exit_config);
        let monitor = PositionMonitor::new(config, reader);

        assert!(monitor.is_auto_exit_enabled());
    }

    #[test]
    fn test_monitor_confirm_auto_exit_not_enabled() {
        let reader = Arc::new(MockPositionReader::new());
        let config = MonitorConfig::new("owner123");
        let mut monitor = PositionMonitor::new(config, reader);

        let result = monitor.confirm_auto_exit("pos1");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not enabled"));
    }

    #[test]
    fn test_monitor_reject_auto_exit_not_enabled() {
        let reader = Arc::new(MockPositionReader::new());
        let config = MonitorConfig::new("owner123");
        let mut monitor = PositionMonitor::new(config, reader);

        let result = monitor.reject_auto_exit("pos1");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not enabled"));
    }

    #[test]
    fn test_monitor_event_auto_exit_pending() {
        let event = MonitorEvent::AutoExitPending {
            position_id: "pos1".to_string(),
            pool_name: "SOL/USDC".to_string(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.25),
            net_pnl_pct: dec!(-20),
            reason: AutoExitReason::ILThresholdBreached,
            expires_at: Utc::now() + chrono::Duration::seconds(300),
        };

        assert!(format!("{:?}", event).contains("AutoExitPending"));
    }

    #[test]
    fn test_monitor_event_auto_exit_executed() {
        let result = AutoExitResult {
            position_id: "pos1".to_string(),
            pool_name: "SOL/USDC".to_string(),
            protocol: Protocol::Orca,
            final_il_ratio: dec!(-0.25),
            final_net_pnl_pct: dec!(-20),
            token_a_withdrawn: dec!(10),
            token_b_withdrawn: dec!(1500),
            fees_a_collected: dec!(0.5),
            fees_b_collected: dec!(75),
            transaction_signature: None,
            exited_at: Utc::now(),
            reason: AutoExitReason::ILThresholdBreached,
        };

        let event = MonitorEvent::AutoExitExecuted(result);
        assert!(format!("{:?}", event).contains("AutoExitExecuted"));
    }

    #[test]
    fn test_monitor_event_auto_exit_failed() {
        let event = MonitorEvent::AutoExitFailed {
            position_id: "pos1".to_string(),
            error: "transaction failed".to_string(),
        };

        assert!(format!("{:?}", event).contains("AutoExitFailed"));
    }

    #[test]
    fn test_monitor_event_auto_exit_expired() {
        let event = MonitorEvent::AutoExitExpired {
            position_id: "pos1".to_string(),
            pool_name: "SOL/USDC".to_string(),
        };

        assert!(format!("{:?}", event).contains("AutoExitExpired"));
    }
}
