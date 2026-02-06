//! LP Strategy wrapper implementing the Strategy trait.
//!
//! Wraps the LP monitoring components from flowpilot-lp into a unified
//! strategy that can be run by the orchestrator.

use std::sync::Arc;
use async_trait::async_trait;
use tokio::sync::watch;
use tracing::{debug, error, info, warn};

use flowpilot_core::config::LpConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Strategy;
use flowpilot_core::types::{RiskProfile, StrategyState};
use flowpilot_lp::{MonitorConfig, MonitorEvent, OrcaClient, PositionMonitor};
use flowpilot_solana::Wallet;

/// LP monitoring strategy that tracks positions and emits alerts.
pub struct LpStrategy {
    config: LpConfig,
    rpc_url: String,
    wallet: Arc<Wallet>,
    initialized: bool,
}

impl LpStrategy {
    /// Create a new LP strategy.
    pub fn new(
        config: LpConfig,
        rpc_url: String,
        wallet: Arc<Wallet>,
    ) -> Self {
        Self {
            config,
            rpc_url,
            wallet,
            initialized: false,
        }
    }
}

#[async_trait]
impl Strategy for LpStrategy {
    fn name(&self) -> &str {
        "lp"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::Low
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        info!(
            pool = %self.config.pool_address,
            dex = ?self.config.dex,
            "initializing LP strategy"
        );

        // Create Orca client to verify connectivity
        let _orca_client = OrcaClient::new(&self.rpc_url);

        // Connectivity will be verified on first position fetch
        info!(
            wallet = %self.wallet.pubkey(),
            rpc_url = %self.rpc_url,
            "LP strategy initialized"
        );

        self.initialized = true;
        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        if !self.initialized {
            return Err(FlowpilotError::Config("LP strategy not initialized".into()));
        }

        info!("LP strategy starting monitoring loop");

        // Create Orca client for position reading
        let orca_client = Arc::new(OrcaClient::new(&self.rpc_url));

        // Configure the monitor
        let monitor_config = MonitorConfig::new(self.wallet.pubkey().to_string())
            .with_interval(self.config.monitor_interval_secs);

        // Create and run the position monitor
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<MonitorEvent>(100);
        let monitor = PositionMonitor::new(monitor_config, orca_client);

        // Spawn the monitor loop
        let monitor_handle = tokio::spawn(async move {
            monitor.run(event_tx).await;
        });

        // Event processing loop
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("LP strategy received shutdown signal");
                        break;
                    }
                }

                Some(event) = event_rx.recv() => {
                    match event {
                        MonitorEvent::OutOfRange { position_id, current_tick, tick_lower, tick_upper, .. } => {
                            warn!(
                                position = %position_id,
                                current_tick,
                                tick_lower,
                                tick_upper,
                                "position went out of range"
                            );
                            // TODO: Send Telegram alert
                            // TODO: Trigger auto-rebalance if configured
                        }

                        MonitorEvent::BackInRange { position_id, .. } => {
                            info!(position = %position_id, "position back in range");
                        }

                        MonitorEvent::ILAlert(alert) => {
                            warn!(
                                position = %alert.position_id,
                                alert_type = ?alert.alert_type,
                                il_ratio = %alert.metrics.il_ratio,
                                "IL alert triggered"
                            );
                            // TODO: Send Telegram alert
                        }

                        MonitorEvent::StatusUpdate { position_id, old_status, new_status } => {
                            info!(
                                position = %position_id,
                                old = ?old_status,
                                new = ?new_status,
                                "position status changed"
                            );
                        }

                        MonitorEvent::PositionError { position_id, error } => {
                            error!(position = %position_id, error = %error, "position monitoring error");
                        }

                        MonitorEvent::TickComplete { positions_checked, out_of_range_count, duration_ms } => {
                            debug!(
                                positions_checked,
                                out_of_range_count,
                                duration_ms,
                                "monitor tick complete"
                            );
                        }
                    }
                }
            }
        }

        // Abort the monitor task
        monitor_handle.abort();

        info!("LP strategy monitoring loop stopped");
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        info!("LP strategy tearing down");
        self.initialized = false;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        if self.initialized {
            StrategyState::Running
        } else {
            StrategyState::Stopped
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use flowpilot_core::config::{DexSource, RebalanceStrategyConfig};

    fn create_test_config() -> LpConfig {
        LpConfig {
            enabled: true,
            pool_address: "test-pool-address".to_string(),
            dex: DexSource::Orca,
            token_a_mint: "So11111111111111111111111111111111111111112".to_string(),
            token_b_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string(),
            rebalance_strategy: RebalanceStrategyConfig::Hold,
            range_lower_pct: Decimal::new(5, 0),
            range_upper_pct: Decimal::new(5, 0),
            rebalance_threshold_pct: Decimal::new(5, 0),
            max_slippage_bps: 50,
            compound_fees: false,
            compound_threshold: Decimal::new(10, 0),
            monitor_interval_secs: 60,
        }
    }

    fn create_test_wallet() -> Arc<Wallet> {
        // Create a temporary keypair file for testing
        // Generate a deterministic but valid 64-byte keypair (32 bytes secret + 32 bytes public)
        let temp_keypair_path = std::env::temp_dir().join(format!("test_kp_{}.json", rand_id()));

        // A valid Solana keypair is 64 bytes: the first 32 are the secret key,
        // the last 32 are derived public key. We'll use a fixed test keypair.
        let test_keypair_bytes: [u8; 64] = [
            174, 47, 154, 16, 202, 193, 206, 113, 199, 190, 53, 133, 169, 175, 31, 56,
            222, 53, 138, 189, 224, 216, 117, 173, 10, 149, 53, 45, 73, 251, 237, 246,
            15, 185, 186, 82, 177, 240, 148, 69, 241, 227, 167, 80, 141, 89, 240, 121,
            121, 35, 172, 247, 68, 251, 226, 218, 48, 63, 176, 109, 168, 89, 238, 135,
        ];

        let json_content = format!("[{}]",
            test_keypair_bytes.iter()
                .map(|b| b.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        std::fs::write(&temp_keypair_path, json_content).unwrap();

        let wallet = Wallet::from_file(&temp_keypair_path).unwrap();
        std::fs::remove_file(&temp_keypair_path).ok();

        Arc::new(wallet)
    }

    fn rand_id() -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    #[test]
    fn test_lp_strategy_new() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let rpc_url = "https://api.mainnet-beta.solana.com".to_string();

        let strategy = LpStrategy::new(config.clone(), rpc_url.clone(), wallet);

        assert_eq!(strategy.name(), "lp");
        assert!(!strategy.initialized);
        assert_eq!(strategy.config.pool_address, "test-pool-address");
    }

    #[test]
    fn test_lp_strategy_name() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        assert_eq!(strategy.name(), "lp");
    }

    #[test]
    fn test_lp_strategy_risk_profile() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        assert_eq!(strategy.risk_profile(), RiskProfile::Low);
    }

    #[test]
    fn test_lp_strategy_current_state_not_initialized() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        assert_eq!(strategy.current_state(), StrategyState::Stopped);
    }

    #[test]
    fn test_lp_strategy_current_state_initialized() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let mut strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        // Manually set initialized to test state
        strategy.initialized = true;
        assert_eq!(strategy.current_state(), StrategyState::Running);
    }

    #[tokio::test]
    async fn test_lp_strategy_run_not_initialized() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let mut strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        let (tx, rx) = tokio::sync::watch::channel(false);
        let result = strategy.run(rx).await;

        assert!(result.is_err());
        match result {
            Err(FlowpilotError::Config(msg)) => {
                assert!(msg.contains("not initialized"));
            }
            _ => panic!("Expected Config error"),
        }
        drop(tx);
    }

    #[tokio::test]
    async fn test_lp_strategy_teardown() {
        let config = create_test_config();
        let wallet = create_test_wallet();
        let mut strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        strategy.initialized = true;
        assert!(strategy.initialized);

        let result = strategy.teardown().await;
        assert!(result.is_ok());
        assert!(!strategy.initialized);
        assert_eq!(strategy.current_state(), StrategyState::Stopped);
    }

    #[test]
    fn test_lp_config_values() {
        let config = create_test_config();

        assert_eq!(config.pool_address, "test-pool-address");
        assert!(matches!(config.dex, DexSource::Orca));
        assert_eq!(config.rebalance_threshold_pct, Decimal::new(5, 0));
        assert_eq!(config.monitor_interval_secs, 60);
        assert!(!config.compound_fees);
    }

    #[test]
    fn test_lp_strategy_with_different_dex() {
        let mut config = create_test_config();
        config.dex = DexSource::Raydium;
        let wallet = create_test_wallet();

        let strategy = LpStrategy::new(config, "https://api.mainnet-beta.solana.com".to_string(), wallet);

        // Should still work with Raydium
        assert_eq!(strategy.name(), "lp");
    }

    #[test]
    fn test_lp_config_enabled_flag() {
        let config = create_test_config();
        assert!(config.enabled);
    }

    #[test]
    fn test_lp_config_slippage() {
        let config = create_test_config();
        assert_eq!(config.max_slippage_bps, 50);
    }

    #[test]
    fn test_lp_config_range_percentages() {
        let config = create_test_config();
        assert_eq!(config.range_lower_pct, Decimal::new(5, 0));
        assert_eq!(config.range_upper_pct, Decimal::new(5, 0));
    }
}
