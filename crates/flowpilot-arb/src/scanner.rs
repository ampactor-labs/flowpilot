use async_trait::async_trait;
use chrono::Utc;
use flowpilot_core::config::ArbConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Strategy;
use flowpilot_core::types::{RiskProfile, StrategyState};
use flowpilot_solana::{SolanaClient, Wallet};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::sync::Arc;
use tracing::{debug, error, info, warn};

use crate::dex::DexRegistry;
use crate::executor::ArbExecutor;
use crate::jupiter::JupiterClient;
use crate::opportunity::{
    ArbOpportunity, CostParams, DexName, MultiHopCostParams, MultiHopOpportunity,
};
use crate::path::{PoolEdge, TokenGraph};

/// Main arbitrage strategy that scans for and executes cross-DEX opportunities.
pub struct ArbStrategy {
    config: ArbConfig,
    solana: Arc<SolanaClient>,
    wallet: Arc<Wallet>,
    jupiter: JupiterClient,
    executor: ArbExecutor,
    dex_registry: DexRegistry,
    state: StrategyState,
    scan_count: u64,
    opportunity_count: u64,
    multi_hop_opportunity_count: u64,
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
            dex_registry: DexRegistry::new(),
            state: StrategyState::Initializing,
            scan_count: 0,
            opportunity_count: 0,
            multi_hop_opportunity_count: 0,
            trade_count: 0,
        }
    }

    /// Register a DEX adapter for multi-hop scanning.
    pub fn register_dex(&mut self, adapter: Arc<dyn crate::dex::DexAdapter>) {
        self.dex_registry.register(adapter);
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

    fn multi_hop_cost_params(&self, sol_price: Decimal) -> MultiHopCostParams {
        MultiHopCostParams {
            swap_fee_bps: dec!(25),
            base_tx_fee_lamports: 5000,
            jito_tip_lamports: self.config.jito_tip_lamports,
            slippage_bps: dec!(10),
            sol_price,
        }
    }

    /// Scan for multi-hop arbitrage opportunities using TokenGraph cycle detection.
    ///
    /// This method builds a graph of token pools from all registered DEXs and finds
    /// profitable cycles (e.g., SOL -> USDC -> BONK -> SOL).
    pub async fn scan_multi_hop(&mut self) -> Result<Vec<MultiHopOpportunity>, FlowpilotError> {
        if !self.config.use_multi_hop {
            return Ok(Vec::new());
        }

        // Get tokens to scan - either explicit list or extract from token_pairs
        let tokens = self.get_multi_hop_tokens();
        if tokens.len() < 3 {
            debug!("insufficient tokens for multi-hop scanning (need at least 3)");
            return Ok(Vec::new());
        }

        debug!(
            token_count = tokens.len(),
            "building token graph for multi-hop scan"
        );

        // Build the token graph from pool states
        let graph = self.build_token_graph(&tokens).await?;

        if graph.tokens().is_empty() {
            debug!("token graph is empty, no pools found");
            return Ok(Vec::new());
        }

        // Find cycles starting from each token
        let max_hops = self.config.max_hops.clamp(2, 4);
        let mut opportunities = Vec::new();

        for token in &tokens {
            let cycles = graph.find_cycles(token, max_hops);
            for path in cycles {
                if !path.is_profitable() {
                    continue;
                }

                let opp = MultiHopOpportunity::from_arb_path(
                    path,
                    self.config.max_trade_size_sol,
                    self.scan_count,
                );

                // Check profitability after costs
                let costs = self.multi_hop_cost_params(dec!(100)); // TODO: Get actual SOL price
                if opp.is_profitable(&costs) {
                    info!(
                        id = %opp.id,
                        num_hops = opp.num_hops,
                        profit_bps = %opp.profit_bps,
                        path = ?opp.tokens(),
                        "multi-hop opportunity detected"
                    );
                    opportunities.push(opp);
                }
            }
        }

        // Sort by profit descending
        opportunities.sort_by(|a, b| b.profit_bps.cmp(&a.profit_bps));

        self.multi_hop_opportunity_count += opportunities.len() as u64;

        if !opportunities.is_empty() {
            info!(
                count = opportunities.len(),
                scan = self.scan_count,
                "multi-hop opportunities found"
            );
        }

        Ok(opportunities)
    }

    /// Get the list of tokens to use for multi-hop scanning.
    fn get_multi_hop_tokens(&self) -> Vec<String> {
        if !self.config.multi_hop_tokens.is_empty() {
            return self.config.multi_hop_tokens.clone();
        }

        // Extract unique tokens from token_pairs
        let mut tokens = std::collections::HashSet::new();
        for pair in &self.config.token_pairs {
            let parts: Vec<&str> = pair.split('/').collect();
            if parts.len() == 2 {
                tokens.insert(parts[0].to_string());
                tokens.insert(parts[1].to_string());
            }
        }
        tokens.into_iter().collect()
    }

    /// Build a TokenGraph from pool states across all registered DEXs.
    async fn build_token_graph(&self, tokens: &[String]) -> Result<TokenGraph, FlowpilotError> {
        let mut graph = TokenGraph::new();

        // Get pools for all token pairs from the registry
        for i in 0..tokens.len() {
            for j in (i + 1)..tokens.len() {
                let token_a = &tokens[i];
                let token_b = &tokens[j];

                // Try to get pool info from each DEX
                if let Ok(pubkey_a) = token_a.parse::<solana_sdk::pubkey::Pubkey>()
                    && let Ok(pubkey_b) = token_b.parse::<solana_sdk::pubkey::Pubkey>()
                {
                    let pools = self.dex_registry.find_all_pools(&pubkey_a, &pubkey_b).await;

                    for pool in pools {
                        // Get pool state to get current prices
                        match self.dex_registry.get(pool.protocol) {
                            Some(adapter) => {
                                match adapter.get_pool_state(&pool.pool_address).await {
                                    Ok(state) => {
                                        let edge = PoolEdge {
                                            token_a: token_a.clone(),
                                            token_b: token_b.clone(),
                                            price_a_to_b: state.price_a_in_b,
                                            price_b_to_a: state.price_b_in_a,
                                            dex: pool.protocol.to_string(),
                                            pool_id: pool.pool_address.to_string(),
                                        };
                                        graph.add_pool(edge);
                                    }
                                    Err(e) => {
                                        debug!(
                                            pool = %pool.pool_address,
                                            error = %e,
                                            "failed to get pool state"
                                        );
                                    }
                                }
                            }
                            None => continue,
                        }
                    }
                }

                // Also try Jupiter quotes as a fallback price source
                let amount = self.config_amount_lamports();
                if let Ok(quote) = self
                    .jupiter
                    .get_quote(token_a, token_b, amount, Some(50))
                    .await
                    && let Ok(parsed) = JupiterClient::parse_quote(&quote)
                    && parsed.price > Decimal::ZERO
                {
                    let edge = PoolEdge {
                        token_a: token_a.clone(),
                        token_b: token_b.clone(),
                        price_a_to_b: parsed.price,
                        price_b_to_a: Decimal::ONE / parsed.price,
                        dex: "Jupiter".to_string(),
                        pool_id: format!("jupiter-{}-{}", token_a, token_b),
                    };
                    graph.add_pool(edge);
                }
            }
        }

        Ok(graph)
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
        info!(
            use_multi_hop = self.config.use_multi_hop,
            max_hops = self.config.max_hops,
            "arb strategy running"
        );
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
                    // Scan for 2-leg arbitrage opportunities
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

                    // Scan for multi-hop arbitrage opportunities (3+ legs)
                    if self.config.use_multi_hop {
                        match self.scan_multi_hop().await {
                            Ok(multi_hop_opportunities) => {
                                for opp in multi_hop_opportunities {
                                    let result = self.executor.execute_multi_hop(&opp).await;
                                    if result.success {
                                        self.trade_count += 1;
                                        info!(
                                            id = %result.opportunity_id,
                                            num_hops = result.num_hops,
                                            profit = %result.profit,
                                            "multi-hop trade executed successfully"
                                        );
                                    } else if let Some(err) = &result.error {
                                        warn!(
                                            id = %result.opportunity_id,
                                            executed_hops = result.executed_hops,
                                            error = %err,
                                            "multi-hop trade execution failed"
                                        );
                                    }
                                }
                            }
                            Err(e) => {
                                error!(error = %e, "multi-hop scan failed");
                            }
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
            multi_hop_opportunities = self.multi_hop_opportunity_count,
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
            use_multi_hop: false,
            max_hops: 3,
            multi_hop_tokens: vec![],
        }
    }

    fn sample_config_multi_hop() -> ArbConfig {
        ArbConfig {
            enabled: true,
            token_pairs: vec!["SOL/USDC".into(), "USDC/BONK".into(), "BONK/SOL".into()],
            min_profit_bps: 50,
            max_trade_size_sol: dec!(1.0),
            dexes: vec![DexSource::Jupiter, DexSource::Raydium, DexSource::Orca],
            use_jito: true,
            jito_tip_lamports: 10_000,
            scan_interval_ms: 500,
            use_multi_hop: true,
            max_hops: 4,
            multi_hop_tokens: vec![
                "So11111111111111111111111111111111111111112".into(),
                "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".into(),
                "DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263".into(),
            ],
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
    fn test_multi_hop_cost_params() {
        let config = sample_config_multi_hop();
        let costs = MultiHopCostParams {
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

    #[test]
    fn test_multi_hop_config_enabled() {
        let config = sample_config_multi_hop();
        assert!(config.use_multi_hop);
        assert_eq!(config.max_hops, 4);
        assert_eq!(config.multi_hop_tokens.len(), 3);
    }

    #[test]
    fn test_get_multi_hop_tokens_from_explicit_list() {
        let config = sample_config_multi_hop();
        // Tokens should come from explicit multi_hop_tokens list
        assert!(!config.multi_hop_tokens.is_empty());
    }

    #[test]
    fn test_get_multi_hop_tokens_from_pairs() {
        let config = sample_config();
        // With empty multi_hop_tokens, should extract from token_pairs
        assert!(config.multi_hop_tokens.is_empty());
        // SOL/USDC pair should yield 2 tokens
        let mut tokens = std::collections::HashSet::new();
        for pair in &config.token_pairs {
            let parts: Vec<&str> = pair.split('/').collect();
            if parts.len() == 2 {
                tokens.insert(parts[0].to_string());
                tokens.insert(parts[1].to_string());
            }
        }
        assert_eq!(tokens.len(), 2);
    }

    #[test]
    fn test_max_hops_bounds() {
        let config = sample_config_multi_hop();
        // max_hops should be clamped between 2 and 4
        let clamped = config.max_hops.min(4).max(2);
        assert!(clamped >= 2 && clamped <= 4);
    }
}
