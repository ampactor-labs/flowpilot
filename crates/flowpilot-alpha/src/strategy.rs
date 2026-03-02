//! Core alpha strategy: scan -> filter -> decide -> execute -> manage.
//!
//! Main loop (every scan_interval_secs):
//! 1. Scan: discover trending tokens via TokenScanner
//! 2. Filter: skip tokens already in open positions
//! 3. Budget: check if budget available for new positions
//! 4. Safety: check each candidate via SafetyGate (respect rate limits)
//! 5. Enter: buy first safe candidate via SwapExecutor
//! 6. Monitor: update prices for all open positions
//! 7. Exit: sell positions hitting trailing stop / take-profit / age limit
//! 8. Notify: log trades, send alerts on entries/exits
//!
//! USDC is the base currency. Buy = USDC -> token, Sell = token -> USDC.

use std::time::Duration;

use async_trait::async_trait;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Strategy;
use flowpilot_core::types::{RiskProfile, StrategyState};

use crate::config::AlphaConfig;
use crate::positions::PositionManager;
use crate::types::{SafetyGate, SwapExecutor, SwapOrder, TokenScanner, USDC_MINT};

/// Signal-driven momentum trading strategy.
pub struct AlphaStrategy {
    config: AlphaConfig,
    scanner: Box<dyn TokenScanner>,
    safety: Box<dyn SafetyGate>,
    executor: Box<dyn SwapExecutor>,
    positions: PositionManager,
    state: StrategyState,
}

impl AlphaStrategy {
    /// Create a new alpha strategy with all dependencies injected.
    pub fn new(
        config: AlphaConfig,
        scanner: Box<dyn TokenScanner>,
        safety: Box<dyn SafetyGate>,
        executor: Box<dyn SwapExecutor>,
        positions: PositionManager,
    ) -> Self {
        Self {
            config,
            scanner,
            safety,
            executor,
            positions,
            state: StrategyState::Initializing,
        }
    }

    /// Execute one full cycle: scan -> filter -> safety -> enter -> monitor -> exit -> save.
    async fn tick(&mut self) -> anyhow::Result<()> {
        // 1. Scan for candidates
        let candidates = self.scanner.scan().await?;
        tracing::info!("Scanned {} candidates", candidates.len());

        // 2. Filter out tokens we already hold
        let open_mints: Vec<String> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.mint.clone())
            .collect();

        let filtered: Vec<_> = candidates
            .into_iter()
            .filter(|c| !open_mints.contains(&c.mint))
            .collect();

        // 3. Budget check
        let budget = self.positions.available_budget();
        let can_enter = budget >= self.config.position_size_usd
            && self.positions.open_positions().len() < self.config.max_positions;

        if can_enter {
            // 4. Safety gate: check top 5 candidates
            let mut safe_candidate = None;
            for candidate in filtered.iter().take(5) {
                let check = self.safety.check_token(&candidate.mint).await?;
                if check.is_safe {
                    safe_candidate = Some(candidate.clone());
                    break;
                }
                tracing::info!(
                    "Safety rejected {} ({}): risk_score={}, level={}",
                    candidate.symbol,
                    candidate.mint,
                    check.risk_score,
                    check.risk_level,
                );
                // Rate limit between safety checks
                tokio::time::sleep(Duration::from_secs(6)).await;
            }

            // 5. Enter position if we found a safe candidate
            if let Some(candidate) = safe_candidate {
                let position_size_usd = self.config.position_size_usd;
                let amount_lamports = (position_size_usd * dec!(1_000_000)).to_u64().unwrap_or(0);

                let order = SwapOrder {
                    input_mint: USDC_MINT.to_string(),
                    output_mint: candidate.mint.clone(),
                    amount_lamports,
                    slippage_bps: Some(100),
                };

                let result = self.executor.execute_swap(&order).await?;

                let token_amount: Decimal = result.out_amount.parse().unwrap_or(Decimal::ZERO);

                let entry_price = if token_amount > Decimal::ZERO {
                    position_size_usd / token_amount
                } else {
                    Decimal::ZERO
                };

                let pos = self.positions.open_position(
                    candidate.mint,
                    candidate.symbol.clone(),
                    entry_price,
                    position_size_usd,
                    token_amount,
                );

                tracing::info!(
                    "ENTERED {} at ${} -- {}",
                    candidate.symbol,
                    entry_price,
                    result.signature,
                );
                tracing::debug!("Position opened: {:?}", pos.id);
            }
        } else {
            tracing::info!(
                "Skipping entry: budget=${}, open={}/{}",
                budget,
                self.positions.open_positions().len(),
                self.config.max_positions,
            );
        }

        // 6. Monitor: update prices for open positions
        let open_positions: Vec<(String, String)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.mint.clone(), p.symbol.clone()))
            .collect();

        for (mint, symbol) in &open_positions {
            match self.executor.get_price(mint).await {
                Ok(price) => {
                    let price_dec = Decimal::try_from(price).unwrap_or(Decimal::ZERO);
                    self.positions.update_price(mint, price_dec);
                }
                Err(e) => {
                    tracing::warn!("Failed to get price for {} ({}): {}", symbol, mint, e);
                }
            }
        }

        // 7. Exit: check for positions that should be closed
        let exits = self.positions.check_exits();
        for (position, reason) in exits {
            // Convert token amount to smallest unit for the sell order
            let token_lamports = position.token_amount.to_u64().unwrap_or(0);

            let order = SwapOrder {
                input_mint: position.mint.clone(),
                output_mint: USDC_MINT.to_string(),
                amount_lamports: token_lamports,
                slippage_bps: Some(200),
            };

            match self.executor.execute_swap(&order).await {
                Ok(result) => {
                    tracing::info!(
                        "EXITED {} -- {:?}, P&L: {}%  sig={}",
                        position.symbol,
                        reason,
                        position.pnl_pct,
                        result.signature,
                    );
                    self.positions.close_position(&position.id, reason);
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to exit {} ({}): {}",
                        position.symbol,
                        position.mint,
                        e,
                    );
                }
            }
        }

        // 8. Save state
        self.positions.save(&self.config.data_dir)?;

        Ok(())
    }
}

#[async_trait]
impl Strategy for AlphaStrategy {
    fn name(&self) -> &str {
        "alpha"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::High
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        self.positions
            .load(&self.config.data_dir)
            .map_err(|e| FlowpilotError::Config(format!("failed to load positions: {e}")))?;

        let (_, open, _, _) = self.positions.summary();
        tracing::info!(
            "Alpha strategy initialized. Budget: ${}, Max positions: {}, Open: {}",
            self.config.total_budget_usd,
            self.config.max_positions,
            open,
        );

        self.state = StrategyState::Running;
        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        self.state = StrategyState::Running;

        loop {
            if *shutdown.borrow() {
                break;
            }

            if let Err(e) = self.tick().await {
                tracing::error!("Alpha tick error: {e}");
            }

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(self.config.scan_interval_secs)) => {},
                _ = shutdown.changed() => { break; }
            }
        }

        self.state = StrategyState::Stopped;
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        self.positions
            .save(&self.config.data_dir)
            .map_err(|e| FlowpilotError::Strategy(format!("failed to save positions: {e}")))?;

        let (total_pnl, open, closed, win_rate) = self.positions.summary();
        tracing::info!(
            "Alpha teardown complete. Total P&L: ${}, Open: {}, Closed: {}, Win rate: {:.1}%",
            total_pnl,
            open,
            closed,
            win_rate * 100.0,
        );

        self.state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.state
    }
}
