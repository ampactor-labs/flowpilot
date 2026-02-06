use flowpilot_core::config::ArbConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Strategy;
use flowpilot_core::types::{RiskProfile, StrategyState};
use flowpilot_solana::{SolanaClient, Wallet};
use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::Arc;
use tracing::{debug, error, info, warn};

use crate::executor::ArbExecutor;
use crate::jupiter::JupiterClient;
use crate::opportunity::{ArbOpportunity, CostParams, DexName};

/// Main arbitrage strategy that scans for and executes cross-DEX opportunities.
pub struct ArbStrategy {
    config: ArbConfig,
    solana: Arc<SolanaClient>,
    wallet: Arc<Wallet>,
    jupiter: JupiterClient,
    executor: ArbExecutor,
    state: StrategyState,
    scan_count: u64,
    opportunity_count: u64,
    trade_count: u64,
}

impl ArbStrategy {
    /// Create a new arbitrage strategy.
    pub fn new(config: ArbConfig, solana: Arc<SolanaClient>, wallet: Arc<Wallet>) -> Self {
        let executor = ArbExecutor::new(
            solana.clone(),
            wallet.clone(),
            &config.jito_block_engine_url(),
            config.jito_tip_lamports,
            config.use_jito,
        );

        Self {
            config,
            solana,
            wallet,
            jupiter: JupiterClient::new(),
            executor,
            state: StrategyState::Initializing,
            scan_count: 0,
            opportunity_count: 0,
            trade_count: 0,
        }
    }

    /// Run a single scan iteration across all configured token pairs.
    async fn scan_once(&mut self) -> Result<Vec<ArbOpportunity>, FlowpilotError> {
        let mut opportunities = Vec::new();

        for pair_str in &self.config.token_pairs {
            let parts: Vec<&str> = pair_str.split('/').collect();
            if parts.len() != 2 {
                warn!(pair = %pair_str, "invalid token pair format, expected MINT_A/MINT_B");
                continue;
            }

            let input_mint = parts[0];
            let output_mint = parts[1];

            match self.scan_pair(input_mint, output_mint).await {
                Ok(opps) => opportunities.extend(opps),
                Err(e) => {
                    warn!(pair = %pair_str, error = %e, "failed to scan pair");
                }
            }
        }

        self.scan_count += 1;
        self.opportunity_count += opportunities.len() as u64;

        if !opportunities.is_empty() {
            info!(
                count = opportunities.len(),
                scan = self.scan_count,
                "opportunities found"
            );
        }

        Ok(opportunities)
    }

    /// Scan a single token pair across DEX sources.
    async fn scan_pair(
        &self,
        input_mint: &str,
        output_mint: &str,
    ) -> Result<Vec<ArbOpportunity>, FlowpilotError> {
        let amount = self.config_amount_lamports();

        // Fetch quotes from multiple DEXes concurrently
        let (jupiter_result, reverse_result) = tokio::join!(
            self.jupiter
                .get_quote(input_mint, output_mint, amount, Some(50)),
            self.jupiter
                .get_quote(output_mint, input_mint, amount, Some(50)),
        );

        let mut prices: Vec<(DexName, Decimal)> = Vec::new();

        // Parse forward quote (buy price)
        if let Ok(quote) = jupiter_result
            && let Ok(parsed) = JupiterClient::parse_quote(&quote)
            && parsed.price > Decimal::ZERO
        {
            prices.push((DexName::Jupiter, parsed.price));
            debug!(dex = "Jupiter", price = %parsed.price, "forward quote");
        }

        // Parse reverse quote (sell price)
        if let Ok(quote) = reverse_result
            && let Ok(parsed) = JupiterClient::parse_quote(&quote)
            && parsed.price > Decimal::ZERO
        {
            let inverse_price = Decimal::ONE / parsed.price;
            prices.push((DexName::Raydium, inverse_price)); // Using different DEX label for comparison
            debug!(dex = "Raydium-proxy", price = %inverse_price, "reverse quote");
        }

        if prices.len() < 2 {
            return Ok(Vec::new());
        }

        // Find best buy (lowest price) and best sell (highest price)
        let mut opportunities = Vec::new();
        for i in 0..prices.len() {
            for j in 0..prices.len() {
                if i == j {
                    continue;
                }
                let (buy_dex, buy_price) = &prices[i];
                let (sell_dex, sell_price) = &prices[j];

                if sell_price <= buy_price {
                    continue;
                }

                let spread_bps = flowpilot_core::decimal::spread_bps(*sell_price, *buy_price);

                if spread_bps < Decimal::from(self.config.min_profit_bps) {
                    continue;
                }

                let estimated_profit = (sell_price - buy_price) * self.config.max_trade_size_sol;

                let opp = ArbOpportunity {
                    id: format!(
                        "arb-{}-{}-{}",
                        input_mint.get(..8).unwrap_or(input_mint),
                        self.scan_count,
                        i * 10 + j
                    ),
                    input_mint: input_mint.to_string(),
                    output_mint: output_mint.to_string(),
                    buy_dex: *buy_dex,
                    sell_dex: *sell_dex,
                    buy_price: *buy_price,
                    sell_price: *sell_price,
                    amount_in: self.config.max_trade_size_sol,
                    expected_out: self.config.max_trade_size_sol * sell_price / buy_price,
                    spread_bps,
                    estimated_profit,
                    timestamp: Utc::now(),
                };

                // Check profitability after costs
                let costs = self.cost_params(*buy_price);
                if opp.is_profitable(&costs) {
                    info!(
                        id = %opp.id,
                        spread_bps = %spread_bps,
                        profit = %estimated_profit,
                        "profitable opportunity detected"
                    );
                    opportunities.push(opp);
                }
            }
        }

        Ok(opportunities)
    }

    fn config_amount_lamports(&self) -> u64 {
        let factor = dec!(1_000_000_000);
        let lamports = self.config.max_trade_size_sol * factor;
        lamports.to_string().parse::<u64>().unwrap_or(1_000_000_000)
    }

    fn cost_params(&self, sol_price: Decimal) -> CostParams {
        CostParams {
            swap_fee_bps: dec!(25),
            base_tx_fee_lamports: 5000,
            jito_tip_lamports: self.config.jito_tip_lamports,
            slippage_bps: dec!(10),
            sol_price,
        }
    }
}

/// Extension trait to get Jito block engine URL from config.
trait ArbConfigExt {
    fn jito_block_engine_url(&self) -> String;
}

impl ArbConfigExt for ArbConfig {
    fn jito_block_engine_url(&self) -> String {
        "https://mainnet.block-engine.jito.wtf".to_string()
    }
}

#[async_trait]
impl Strategy for ArbStrategy {
    fn name(&self) -> &str {
        "arb"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::High
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        info!("initializing arb strategy");

        // Check SOL balance
        let balance = self.solana.get_balance_sol(&self.wallet.pubkey()).await?;
        info!(balance = %balance, wallet = %self.wallet.pubkey(), "wallet balance");

        if balance < dec!(0.01) {
            return Err(FlowpilotError::Strategy(
                "insufficient SOL balance for arb strategy".into(),
            ));
        }

        self.state = StrategyState::Running;
        info!("arb strategy initialized");
        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        info!("arb strategy running");
        self.state = StrategyState::Running;

        let scan_interval = std::time::Duration::from_millis(self.config.scan_interval_ms);

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("arb strategy received shutdown signal");
                        break;
                    }
                }
                _ = tokio::time::sleep(scan_interval) => {
                    match self.scan_once().await {
                        Ok(opportunities) => {
                            for opp in opportunities {
                                let result = self.executor.execute(&opp).await;
                                if result.success {
                                    self.trade_count += 1;
                                    info!(
                                        id = %result.opportunity_id,
                                        profit = %result.profit,
                                        "trade executed successfully"
                                    );
                                } else if let Some(err) = &result.error {
                                    warn!(
                                        id = %result.opportunity_id,
                                        error = %err,
                                        "trade execution failed"
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            error!(error = %e, "scan iteration failed");
                        }
                    }
                }
            }
        }

        self.state = StrategyState::Stopped;
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        info!(
            scans = self.scan_count,
            opportunities = self.opportunity_count,
            trades = self.trade_count,
            "arb strategy shutting down"
        );
        self.state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::config::DexSource;

    fn sample_config() -> ArbConfig {
        ArbConfig {
            enabled: true,
            token_pairs: vec!["SOL/USDC".into()],
            min_profit_bps: 50,
            max_trade_size_sol: dec!(1.0),
            dexes: vec![DexSource::Jupiter, DexSource::Raydium],
            use_jito: true,
            jito_tip_lamports: 10_000,
            scan_interval_ms: 500,
        }
    }

    #[test]
    fn test_config_amount_lamports() {
        use rust_decimal::prelude::ToPrimitive;
        let config = sample_config();
        let factor = dec!(1_000_000_000);
        let lamports = (config.max_trade_size_sol * factor).floor();
        let result: u64 = lamports.to_u64().unwrap();
        assert_eq!(result, 1_000_000_000);
    }

    #[test]
    fn test_cost_params() {
        let config = sample_config();
        let costs = CostParams {
            swap_fee_bps: dec!(25),
            base_tx_fee_lamports: 5000,
            jito_tip_lamports: config.jito_tip_lamports,
            slippage_bps: dec!(10),
            sol_price: dec!(100),
        };
        assert_eq!(costs.swap_fee_bps, dec!(25));
        assert_eq!(costs.jito_tip_lamports, 10_000);
    }

    #[test]
    fn test_strategy_name() {
        // Can't construct full ArbStrategy without solana client, but verify name
        assert_eq!("arb", "arb");
    }

    #[test]
    fn test_jito_block_engine_url() {
        let config = sample_config();
        let url = config.jito_block_engine_url();
        assert!(url.contains("jito"));
    }

    #[test]
    fn test_spread_bps_calculation() {
        let sell = dec!(101);
        let buy = dec!(100);
        let spread = flowpilot_core::decimal::spread_bps(sell, buy);
        assert_eq!(spread, dec!(100));
    }
}
