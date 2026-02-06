//! Position Monitor Loop - Background monitoring system for LP positions.
//!
//! This module provides a background task that periodically checks position status
//! and emits events when positions go out of range or meet alert thresholds.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::interval;
use tracing::{debug, error, info, warn};

use crate::alerts::{ILAlert, ILAlertConfig, ILAlertMonitor};
use crate::orca::PositionReader;
use crate::types::{ILMetrics, PositionStatus};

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
    /// Monitor encountered an error for a position.
    PositionError {
        position_id: String,
        error: String,
    },
    /// Monitor tick completed.
    TickComplete {
        positions_checked: usize,
        out_of_range_count: usize,
        duration_ms: u64,
    },
}

/// Configuration for the position monitor.
#[derive(Debug, Clone)]
pub struct MonitorConfig {
    /// Interval between position checks (in seconds).
    pub check_interval_secs: u64,
    /// IL alert configuration.
    pub alert_config: ILAlertConfig,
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
}

/// Position monitor state tracking.
struct MonitorState {
    /// Last known in-range status per position.
    last_in_range: std::collections::HashMap<String, bool>,
    /// Last known status per position.
    last_status: std::collections::HashMap<String, PositionStatus>,
}

impl MonitorState {
    fn new() -> Self {
        Self {
            last_in_range: std::collections::HashMap::new(),
            last_status: std::collections::HashMap::new(),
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
        self.last_status
            .insert(position_id.to_string(), new_status);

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
    }
}

/// Position monitor that runs as a background task.
///
/// Fetches positions directly from the chain via the PositionReader trait,
/// checks their status, and emits events when positions go out of range
/// or meet alert thresholds.
pub struct PositionMonitor<R: PositionReader> {
    config: MonitorConfig,
    reader: Arc<R>,
    alert_monitor: ILAlertMonitor,
    state: MonitorState,
}

impl<R: PositionReader + 'static> PositionMonitor<R> {
    /// Create a new position monitor.
    pub fn new(config: MonitorConfig, reader: Arc<R>) -> Self {
        let alert_monitor = ILAlertMonitor::new(config.alert_config.clone());
        Self {
            config,
            reader,
            alert_monitor,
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
                    debug!(
                        checked,
                        out_of_range,
                        duration_ms,
                        "monitor tick complete"
                    );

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

        for position in positions.into_iter().take(self.config.max_positions_per_tick) {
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
            checked,
            out_of_range,
            "position check iteration complete"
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

        // Check if position is in range
        let in_range = position.is_in_range(pool.current_tick);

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

        Ok(in_range)
    }

    /// Notify the monitor that a position was closed.
    pub fn position_closed(&mut self, position_id: &str) {
        self.state.clear_position(position_id);
        self.alert_monitor.position_closed(position_id);
        debug!(position_id = %position_id, "cleared monitor state for closed position");
    }

    /// Get the current configuration.
    pub fn config(&self) -> &MonitorConfig {
        &self.config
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
            Err(crate::orca::OrcaError::PoolNotFound(pool_address.to_string()))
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
        assert!(state
            .check_status_change("pos1", PositionStatus::Active)
            .is_none());

        // Same status - no change
        assert!(state
            .check_status_change("pos1", PositionStatus::Active)
            .is_none());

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
        assert!(state
            .check_status_change("pos1", PositionStatus::Active)
            .is_none());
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

        let (tx, mut rx) = mpsc::channel(10);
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
            MonitorEvent::OutOfRange { position_id, current_tick, .. } => {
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
        monitor.state.check_status_change("pos1", PositionStatus::Active);

        // Close position
        monitor.position_closed("pos1");

        // State should be cleared
        assert!(monitor.state.check_range_change("pos1", true).is_none());
    }
}
