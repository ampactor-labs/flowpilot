use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{RwLock, watch};
use tracing::{error, info, warn};

use flowpilot_core::config::{AppConfig, TradingMode};
use flowpilot_core::traits::{Exchange, Notifier, RiskGate, Strategy};
use flowpilot_core::types::Alert;
use flowpilot_exchange::CexClient;
use flowpilot_grid::GridStrategy;
use flowpilot_paper::PaperExchange;
use flowpilot_risk::RiskManager;
use rust_decimal::Decimal;
use solana_sdk::signer::Signer;

use crate::cli::StrategyChoice;
use crate::lp_strategy::LpStrategy;

/// Receivers returned from `create_edge_strategy` when TUI mode is active.
struct TuiHandles {
    state_rx: watch::Receiver<flowpilot_edge::TuiState>,
    event_rx: tokio::sync::mpsc::Receiver<flowpilot_edge::TuiEvent>,
}

/// Main orchestrator that initializes and runs trading strategies.
pub struct Orchestrator {
    config: AppConfig,
    strategy_choice: StrategyChoice,
    /// Path to the TOML config file (for hot-reload support).
    config_path: Option<std::path::PathBuf>,
    /// When true, spawn a TUI dashboard alongside the edge strategy.
    tui: bool,
}

impl Orchestrator {
    pub fn new(config: AppConfig, strategy_choice: StrategyChoice) -> Self {
        Self {
            config,
            strategy_choice,
            config_path: None,
            tui: false,
        }
    }

    /// Set the config file path to enable hot-reload in strategies that support it.
    pub fn set_config_path(&mut self, path: std::path::PathBuf) {
        self.config_path = Some(path);
    }

    /// Enable TUI dashboard mode. When set, TUI channels are created and the
    /// dashboard is spawned alongside the edge strategy.
    pub fn set_tui_mode(&mut self, tui: bool) {
        self.tui = tui;
    }

    /// Run the orchestrator: initialize services and start strategies.
    pub async fn run(self) -> Result<(), anyhow::Error> {
        info!(mode = ?self.config.mode, "starting orchestrator");

        // Initialize notifications (optional)
        let notifier: Option<Arc<dyn Notifier>> = if let Some(ref tg_config) = self.config.telegram
        {
            let n = flowpilot_notify::telegram::TelegramNotifier::new(tg_config);
            let n: Arc<dyn Notifier> = Arc::new(n);

            let mut startup_msg = format!("flowpilot starting in {:?} mode", self.config.mode);

            // Include edge commands when edge strategy is active
            if matches!(
                self.strategy_choice,
                StrategyChoice::Edge | StrategyChoice::All
            ) && self.config.edge.as_ref().is_some_and(|e| e.enabled)
            {
                startup_msg.push_str(
                    "\n\nCommands:\n\
                     /edge status  -- positions, PnL, budget\n\
                     /edge close &lt;sym|all&gt;  -- force-close\n\
                     /edge pause / resume  -- toggle entries\n\
                     /edge config  -- show config\n\
                     /edge gas  -- SOL balance\n\
                     /edge reset  -- reset positions",
                );
            }

            n.send_alert(Alert::info("Bot Starting", startup_msg))
                .await
                .ok();
            Some(n)
        } else {
            warn!("no telegram config - notifications disabled");
            None
        };

        // Initialize risk manager
        let risk_gate = Arc::new(RwLock::new(RiskManager::new(&self.config.risk)));

        // Create exchange client (real or paper)
        let exchange: Arc<dyn Exchange> = self.create_exchange()?;

        // Initialize P&L persistence
        let _trade_store = flowpilot_pnl::persistence::TradeStore::open(&self.config.db_path)
            .map_err(|e| anyhow::anyhow!("failed to open trade store: {}", e))?;
        info!(db_path = %self.config.db_path, "trade store initialized");

        // Set up shutdown channel early so TUI can receive it
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Signal handler (SIGINT + SIGTERM)
        let shutdown_tx_clone = shutdown_tx.clone();
        let notifier_clone = notifier.clone();
        tokio::spawn(async move {
            let mut sigterm =
                signal(SignalKind::terminate()).expect("failed to listen for SIGTERM");
            let signal_name = tokio::select! {
                _ = tokio::signal::ctrl_c() => "SIGINT",
                _ = sigterm.recv() => "SIGTERM",
            };
            info!("received {signal_name}, initiating graceful shutdown");
            if let Some(ref n) = notifier_clone {
                n.send_alert(Alert::warning(
                    "Shutting Down",
                    format!("{signal_name} received"),
                ))
                .await
                .ok();
            }
            let _ = shutdown_tx_clone.send(true);
        });

        // Collect strategies to run
        let mut strategies: Vec<Box<dyn Strategy>> = Vec::new();

        // Grid strategy
        if matches!(
            self.strategy_choice,
            StrategyChoice::Grid | StrategyChoice::All
        ) && let Some(ref grid_config) = self.config.grid
            && grid_config.enabled
        {
            let strategy =
                GridStrategy::new(grid_config.clone(), exchange.clone(), risk_gate.clone());
            strategies.push(Box::new(strategy));
            info!(pair = %grid_config.pair, "grid strategy enabled");
        }

        // Arb strategy
        if matches!(
            self.strategy_choice,
            StrategyChoice::Arb | StrategyChoice::All
        ) && let Some(ref arb_config) = self.config.arb
            && arb_config.enabled
        {
            if let Some(ref sol_config) = self.config.solana {
                match self.create_arb_strategy(arb_config, sol_config) {
                    Ok(arb_strategy) => {
                        strategies.push(arb_strategy);
                        info!("arb strategy enabled (Solana)");
                    }
                    Err(e) => {
                        error!(error = %e, "failed to initialize arb strategy");
                        if let Some(ref n) = notifier {
                            n.send_alert(Alert::critical("Arb Init Failed", e.to_string()))
                                .await
                                .ok();
                        }
                    }
                }
            } else {
                warn!("arb strategy enabled but no solana config");
            }
        }

        // LP strategy
        if matches!(
            self.strategy_choice,
            StrategyChoice::Lp | StrategyChoice::All
        ) && let Some(ref lp_config) = self.config.lp
            && lp_config.enabled
        {
            if let Some(ref sol_config) = self.config.solana {
                match self.create_lp_strategy(lp_config, sol_config) {
                    Ok(lp_strategy) => {
                        strategies.push(lp_strategy);
                        info!(pool = %lp_config.pool_address, "lp strategy enabled");
                    }
                    Err(e) => {
                        error!(error = %e, "failed to initialize LP strategy");
                        if let Some(ref n) = notifier {
                            n.send_alert(Alert::critical("LP Init Failed", e.to_string()))
                                .await
                                .ok();
                        }
                    }
                }
            } else {
                warn!("lp strategy enabled but no solana config");
            }
        }

        // DCA strategy
        if matches!(
            self.strategy_choice,
            StrategyChoice::Dca | StrategyChoice::All
        ) && let Some(ref dca_config) = self.config.dca
            && dca_config.enabled
        {
            // Convert from flowpilot_core::config::DcaConfig to flowpilot_dca::DcaConfig
            let dca_strategy_config = flowpilot_dca::DcaConfig {
                enabled: dca_config.enabled,
                pair: dca_config.pair.clone(),
                purchase_amount_usd: dca_config.purchase_amount_usd,
                interval_secs: dca_config.interval_secs,
                seed_budget_usd: dca_config.seed_budget_usd,
                max_price_usd: dca_config.max_price_usd,
                min_price_usd: dca_config.min_price_usd,
                use_jito: dca_config.use_jito,
                jito_tip_lamports: dca_config.jito_tip_lamports,
            };
            let dca_strategy = flowpilot_dca::DcaStrategy::new(
                dca_strategy_config,
                exchange.clone(),
                risk_gate.clone(),
            );
            strategies.push(Box::new(dca_strategy));
            info!(pair = %dca_config.pair, "dca strategy enabled");
        }

        // Funding-rate arbitrage (delta-neutral). See docs/STRATEGY_REVIEW.md §4.
        // Runs with a static/mocked FundingRateSource until a real perp adapter
        // lands. Paper mode only for now.
        if matches!(
            self.strategy_choice,
            StrategyChoice::FundingArb | StrategyChoice::All
        ) && let Some(ref fa_config) = self.config.funding_arb
            && fa_config.enabled
        {
            let strategy_config = flowpilot_funding_arb::FundingArbConfig {
                enabled: fa_config.enabled,
                pair: fa_config.pair.clone(),
                perp_symbol: fa_config.perp_symbol.clone(),
                seed_budget_usd: fa_config.seed_budget_usd,
                position_notional_usd: fa_config.position_notional_usd,
                max_position_notional_usd: fa_config.max_position_notional_usd,
                max_gross_leverage: fa_config.max_gross_leverage,
                min_annualised_funding_bps: fa_config.min_annualised_funding_bps,
                exit_annualised_funding_bps: fa_config.exit_annualised_funding_bps,
                funding_interval_secs: fa_config.funding_interval_secs,
                poll_interval_secs: fa_config.poll_interval_secs,
                hedge_skew_tolerance_pct: fa_config.hedge_skew_tolerance_pct,
                max_daily_funding_paid_usd: fa_config.max_daily_funding_paid_usd,
                taker_fee_bps: fa_config.taker_fee_bps,
                slippage_bps: fa_config.slippage_bps,
            };
            // Mock funding source — start with the configured entry bps so a
            // paper run will open a position immediately. Replace with a real
            // adapter (Drift, Hyperliquid, …) once one exists.
            let initial_snapshot = flowpilot_funding_arb::FundingRateSnapshot {
                symbol: fa_config.perp_symbol.clone(),
                mark_price: Decimal::ONE_HUNDRED,
                annualised_bps: fa_config.min_annualised_funding_bps,
                next_funding_at: None,
                observed_at: chrono::Utc::now(),
            };
            let funding_source: Arc<dyn flowpilot_funding_arb::FundingRateSource> = Arc::new(
                flowpilot_funding_arb::StaticFundingRateSource::new(initial_snapshot),
            );
            let fa_strategy = flowpilot_funding_arb::FundingArbStrategy::new(
                strategy_config,
                exchange.clone(),
                risk_gate.clone(),
                funding_source,
            );
            strategies.push(Box::new(fa_strategy));
            info!(
                pair = %fa_config.pair,
                perp = %fa_config.perp_symbol,
                budget = %fa_config.seed_budget_usd,
                "funding-arb strategy enabled (paper, mock funding source)"
            );
        }

        // Alpha strategy
        if matches!(
            self.strategy_choice,
            StrategyChoice::Alpha | StrategyChoice::All
        ) && let Some(ref alpha_config) = self.config.alpha
            && alpha_config.enabled
        {
            if let Some(ref sol_config) = self.config.solana {
                match self.create_alpha_strategy(alpha_config, sol_config, risk_gate.clone()) {
                    Ok(alpha_strategy) => {
                        strategies.push(alpha_strategy);
                        info!(
                            budget = %alpha_config.seed_budget_usd,
                            max_positions = alpha_config.max_positions,
                            "alpha strategy enabled"
                        );
                    }
                    Err(e) => {
                        error!(error = %e, "failed to initialize alpha strategy");
                        if let Some(ref n) = notifier {
                            n.send_alert(Alert::critical("Alpha Init Failed", e.to_string()))
                                .await
                                .ok();
                        }
                    }
                }
            } else {
                warn!("alpha strategy enabled but no solana config");
            }
        }

        // Edge strategy — command channel created here so Telegram and TUI can share it
        if matches!(
            self.strategy_choice,
            StrategyChoice::Edge | StrategyChoice::All
        ) && let Some(ref edge_config) = self.config.edge
            && edge_config.enabled
        {
            if let Some(ref sol_config) = self.config.solana {
                // Create the actual command channel for strategy consumption
                let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();

                // Spawn Telegram command listener with a clone of the tx
                if let Some(ref tg_config) = self.config.telegram {
                    crate::telegram_bot::spawn_edge_command_listener(
                        tg_config.bot_token.clone(),
                        tg_config.chat_id,
                        command_tx.clone(),
                    );
                    info!("edge Telegram command listener spawned");
                }

                match self.create_edge_strategy(
                    edge_config,
                    sol_config,
                    risk_gate.clone(),
                    notifier.clone(),
                    Some(command_rx),
                ) {
                    Ok((edge_strategy, tui_handles)) => {
                        strategies.push(edge_strategy);
                        let mode_label = if edge_config.paper_mode {
                            "PAPER"
                        } else {
                            "LIVE"
                        };
                        info!("============================================");
                        info!("  EDGE STRATEGY — {} MODE", mode_label);
                        info!("--------------------------------------------");
                        info!("  Budget:    ${:.2}", edge_config.seed_budget_usd);
                        info!("  Max slots: {}", edge_config.max_positions);
                        info!("============================================");

                        // If TUI mode, spawn the TUI dashboard
                        if let Some(handles) = tui_handles {
                            let tui_command_tx = command_tx.clone();
                            let tui_shutdown_rx = shutdown_rx.clone();
                            tokio::spawn(async move {
                                if let Err(e) = flowpilot_tui::run_tui(
                                    handles.state_rx,
                                    handles.event_rx,
                                    tui_command_tx,
                                    tui_shutdown_rx,
                                )
                                .await
                                {
                                    tracing::error!(error = %e, "TUI exited with error");
                                }
                            });
                            info!("TUI dashboard spawned");
                        }
                    }
                    Err(e) => {
                        error!(error = %e, "failed to initialize edge strategy");
                        if let Some(ref n) = notifier {
                            n.send_alert(Alert::critical("Edge Init Failed", e.to_string()))
                                .await
                                .ok();
                        }
                    }
                }
            } else {
                warn!("edge strategy enabled but no solana config");
            }
        }

        if strategies.is_empty() {
            warn!("no strategies enabled, nothing to do");
            return Ok(());
        }

        // Initialize all strategies
        for strategy in &mut strategies {
            info!(name = strategy.name(), "initializing strategy");
            strategy.initialize().await.map_err(|e| {
                anyhow::anyhow!("failed to initialize strategy {}: {}", strategy.name(), e)
            })?;
        }

        // Spawn each strategy as a tokio task
        let mut handles = Vec::new();
        for mut strategy in strategies {
            let shutdown_rx = shutdown_rx.clone();
            let name = strategy.name().to_string();

            let handle = tokio::spawn(async move {
                info!(strategy = %name, "starting strategy");
                match strategy.run(shutdown_rx).await {
                    Ok(()) => info!(strategy = %name, "strategy exited normally"),
                    Err(e) => error!(strategy = %name, error = %e, "strategy exited with error"),
                }

                info!(strategy = %name, "tearing down strategy");
                match tokio::time::timeout(Duration::from_secs(30), strategy.teardown()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        error!(strategy = %name, error = %e, "strategy teardown failed")
                    }
                    Err(_) => warn!(strategy = %name, "strategy teardown timed out after 30s"),
                }
            });
            handles.push(handle);
        }

        // Wait for all strategy tasks to complete
        for handle in handles {
            if let Err(e) = handle.await {
                error!(error = %e, "strategy task panicked");
            }
        }

        if let Some(ref n) = notifier {
            n.send_alert(Alert::info("Bot Stopped", "all strategies have stopped"))
                .await
                .ok();
        }

        info!("all strategies stopped, orchestrator exiting");
        Ok(())
    }

    /// Create the appropriate exchange client based on trading mode.
    fn create_exchange(&self) -> Result<Arc<dyn Exchange>, anyhow::Error> {
        match self.config.mode {
            TradingMode::Paper => {
                let price_source: Arc<dyn Exchange> = if let Some(ref cex_config) = self.config.cex
                {
                    Arc::new(CexClient::new(cex_config.clone()))
                } else {
                    return Err(anyhow::anyhow!(
                        "paper mode requires cex config for price data"
                    ));
                };

                let mut initial_balances = HashMap::new();
                initial_balances.insert("USDT".to_string(), Decimal::new(10_000, 0));
                initial_balances.insert("BTC".to_string(), Decimal::ZERO);
                initial_balances.insert("ETH".to_string(), Decimal::ZERO);
                initial_balances.insert("SOL".to_string(), Decimal::ZERO);

                let paper = PaperExchange::new(price_source, initial_balances);
                Ok(Arc::new(paper))
            }
            TradingMode::Live => {
                let cex_config = self
                    .config
                    .cex
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("live mode requires cex configuration"))?;
                Ok(Arc::new(CexClient::new(cex_config.clone())))
            }
        }
    }

    /// Create the Solana arb strategy.
    fn create_arb_strategy(
        &self,
        arb_config: &flowpilot_core::config::ArbConfig,
        sol_config: &flowpilot_core::config::SolanaConfig,
    ) -> Result<Box<dyn Strategy>, anyhow::Error> {
        let solana_client = flowpilot_solana::SolanaClient::new(sol_config)
            .map_err(|e| anyhow::anyhow!("failed to create Solana client: {}", e))?;
        let wallet = flowpilot_solana::Wallet::from_file(&sol_config.keypair_path)
            .map_err(|e| anyhow::anyhow!("failed to load Solana wallet: {}", e))?;

        info!(pubkey = %wallet.pubkey(), "solana wallet loaded");

        let strategy = flowpilot_arb::ArbStrategy::new(
            arb_config.clone(),
            Arc::new(solana_client),
            Arc::new(wallet),
        );

        Ok(Box::new(strategy))
    }

    /// Create the alpha signal-driven strategy.
    fn create_alpha_strategy(
        &self,
        alpha_config: &flowpilot_core::config::AlphaConfig,
        sol_config: &flowpilot_core::config::SolanaConfig,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
    ) -> Result<Box<dyn Strategy>, anyhow::Error> {
        let keypair = solana_sdk::signer::keypair::read_keypair_file(&sol_config.keypair_path)
            .map_err(|e| anyhow::anyhow!("failed to load Solana keypair: {}", e))?;

        info!(pubkey = %keypair.pubkey(), "solana wallet loaded for alpha");

        let keypair = Arc::new(keypair);
        let config = alpha_config.clone();

        let scanner = Box::new(flowpilot_alpha::AlphaScanner::new(config.clone()));
        let safety = Box::new(flowpilot_alpha::TokensafeClient::new(config.clone()));
        let executor = Box::new(flowpilot_alpha::JupiterUltraExecutor::new(
            config.clone(),
            keypair,
        ));
        let positions = flowpilot_alpha::PositionManager::new(config.clone());

        let strategy = flowpilot_alpha::AlphaStrategy::new(
            config, scanner, safety, executor, positions, risk_gate,
        );

        Ok(Box::new(strategy))
    }

    /// Create the edge signal-driven strategy with on-chain exits.
    ///
    /// The command channel is created by the caller so Telegram and TUI can
    /// share the same sender. Returns optional `TuiHandles` when TUI mode
    /// is active.
    fn create_edge_strategy(
        &self,
        edge_config: &flowpilot_core::config::EdgeConfig,
        sol_config: &flowpilot_core::config::SolanaConfig,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
        notifier: Option<Arc<dyn Notifier>>,
        command_rx: Option<tokio::sync::mpsc::UnboundedReceiver<flowpilot_edge::EdgeCommand>>,
    ) -> Result<(Box<dyn Strategy>, Option<TuiHandles>), anyhow::Error> {
        let keypair = solana_sdk::signer::keypair::read_keypair_file(&sol_config.keypair_path)
            .map_err(|e| anyhow::anyhow!("failed to load Solana keypair: {}", e))?;

        let wallet_pubkey = keypair.pubkey();
        info!(pubkey = %wallet_pubkey, "solana wallet loaded for edge");

        // Create SolanaClient for gas balance monitoring
        let sol_client = match flowpilot_solana::SolanaClient::new(sol_config) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "failed to create SolanaClient for gas monitoring, continuing without");
                None
            }
        };

        // Create TUI channels when TUI mode is active
        let (tui_state_tx, tui_event_tx, tui_handles) = if self.tui {
            let (state_tx, state_rx) = watch::channel(flowpilot_edge::TuiState::default());
            let (event_tx, event_rx) = tokio::sync::mpsc::channel(1000);
            (
                Some(state_tx),
                Some(event_tx),
                Some(TuiHandles { state_rx, event_rx }),
            )
        } else {
            (None, None, None)
        };

        let keypair = std::sync::Arc::new(keypair);
        let config = edge_config.clone();

        let scanner = Box::new(flowpilot_edge::EdgeScanner::new(config.clone()));
        let positions = flowpilot_edge::EdgePositionManager::new(config.clone());
        let mut copy_trader = flowpilot_edge::CopyTrader::new(config.clone());

        // Create shared wallet list for both wallet_discovery and PumpPortal WS
        let shared_wallets =
            flowpilot_edge::wallet_discovery::create_shared_wallet_list(&config.copy_wallets);

        // Wire CopyTrader to shared wallet list so discovery updates propagate
        copy_trader.set_shared_wallets(shared_wallets.clone());

        let shared_scores = flowpilot_edge::wallet_discovery::create_shared_scored_wallet_list();

        // Create SolanaTrackerClient early so it can be shared with discovery and copy trader
        let st_client = config
            .solana_tracker_api_key
            .as_ref()
            .map(|key| Arc::new(flowpilot_edge::SolanaTrackerClient::new(key.clone())));

        // Wire ST client into copy trader for primary wallet trade fetching
        if let Some(ref client) = st_client {
            copy_trader.set_solana_tracker(client.clone());
        }

        // Build safety gate with bundler detection wired to ST client
        let mut safety_gate = flowpilot_edge::EdgeSafetyGate::new(config.clone());
        if let Some(ref client) = st_client {
            safety_gate.set_solana_tracker(client.clone());
        }
        let safety = Box::new(safety_gate);

        if config.wallet_discovery_enabled {
            flowpilot_edge::wallet_discovery::spawn_discovery(
                shared_wallets.clone(),
                shared_scores.clone(),
                config.copy_wallets.clone(),
                config.wallet_discovery_top_n,
                config.wallet_discovery_refresh_hours,
                config.wallet_discovery_timeframe,
                config.wallet_min_win_rate,
                st_client.clone(),
            );
        }

        // Spawn unified PumpPortal WebSocket (migrations + wallet trades on one connection)
        let held_mints = flowpilot_edge::pumpfun_stream::create_shared_mint_set();
        let dump_config = if config.dump_detect_enabled {
            Some(flowpilot_edge::pumpfun_stream::DumpDetectConfig {
                enabled: true,
                sell_threshold_pct: config.dump_sell_threshold_pct,
                pattern_window_secs: config.dump_pattern_window_secs,
            })
        } else {
            None
        };

        let subscribe_new_tokens = config.curve_trading_enabled;
        let shared_wallets_for_helius = shared_wallets.clone();
        let streams = flowpilot_edge::pumpfun_stream::spawn_unified_stream(
            shared_wallets,
            subscribe_new_tokens,
            held_mints.clone(),
            dump_config,
        );
        let pumpfun_rx = Some(streams.graduation_rx);
        let wallet_trade_rx = Some(streams.wallet_trade_rx);
        let token_trade_rx = streams.token_trade_rx;
        let token_subscribe_tx = streams.token_subscribe_tx;
        let dump_alert_rx = streams.dump_alert_rx;

        // Spawn Helius Enhanced WebSocket for real-time copy wallet monitoring
        let helius_wallet_trade_rx = if config.copy_trade_enabled
            && config.helius_ws_enabled
            && config.helius_api_key.is_some()
        {
            let streams = flowpilot_edge::helius_stream::spawn_helius_stream(
                config.helius_api_key.clone().unwrap(),
                shared_wallets_for_helius,
            );
            info!("helius enhanced ws spawned for copy wallet monitoring");
            Some(streams.wallet_trade_rx)
        } else {
            None
        };

        // Spawn BondingCurveTracker when curve trading is enabled.
        // When disabled, route token_trade_rx to EdgeDeps for RT price feed.
        let (curve_signal_rx, edge_token_trade_rx) = if config.curve_trading_enabled {
            let new_token_rx = streams.new_token_rx;
            let safety_for_tracker = flowpilot_edge::EdgeSafetyGate::new(config.clone());
            let (tracker, signal_rx) = flowpilot_edge::curve_tracker::BondingCurveTracker::new(
                config.clone(),
                safety_for_tracker,
                token_subscribe_tx,
                token_trade_rx,
                new_token_rx,
            );
            tokio::spawn(tracker.run());
            info!("bonding curve tracker spawned");
            (Some(signal_rx), None)
        } else {
            drop(streams.new_token_rx);
            drop(token_subscribe_tx);
            (None, Some(token_trade_rx)) // → edge strategy for RT price feed
        };

        // Paper vs live: ONLY the executor and trigger differ.
        // All other deps (scanner, safety, streams, copy_trader) are identical.
        let wallet_keypair_for_deps = if config.paper_mode {
            None
        } else {
            Some(keypair.clone())
        };
        let (executor, trigger): (
            Box<dyn flowpilot_edge::SwapExecutor>,
            Box<dyn flowpilot_edge::TriggerManager>,
        ) = if config.paper_mode {
            (
                Box::new(flowpilot_edge::PaperExecutor::new(config.clone())),
                Box::new(flowpilot_edge::PaperTriggerManager::new(config.clone())),
            )
        } else {
            (
                Box::new(flowpilot_edge::EdgeExecutor::new(
                    config.clone(),
                    keypair.clone(),
                )),
                Box::new(flowpilot_edge::EdgeTriggerManager::new(
                    config.clone(),
                    keypair,
                )),
            )
        };

        let deps = flowpilot_edge::EdgeDeps {
            scanner,
            safety,
            executor,
            trigger,
            copy_trader,
            risk_gate,
            notifier,
            sol_client,
            wallet_pubkey: Some(wallet_pubkey),
            command_rx,
            pumpfun_rx,
            wallet_trade_rx,
            dump_alert_rx: Some(dump_alert_rx),
            solana_tracker: st_client.clone(),
            curve_signal_rx,
            held_mints: Some(held_mints),
            wallet_keypair: wallet_keypair_for_deps,
            helius_wallet_trade_rx,
            token_trade_rx: edge_token_trade_rx,
            tui_state_tx,
            tui_event_tx,
        };
        let mut strategy = flowpilot_edge::EdgeStrategy::new(config, positions, deps);
        if let Some(ref path) = self.config_path {
            strategy.set_config_path(path.clone());
        }
        Ok((Box::new(strategy), tui_handles))
    }

    /// Create the LP monitoring strategy.
    fn create_lp_strategy(
        &self,
        lp_config: &flowpilot_core::config::LpConfig,
        sol_config: &flowpilot_core::config::SolanaConfig,
    ) -> Result<Box<dyn Strategy>, anyhow::Error> {
        let wallet = flowpilot_solana::Wallet::from_file(&sol_config.keypair_path)
            .map_err(|e| anyhow::anyhow!("failed to load Solana wallet: {}", e))?;

        info!(pubkey = %wallet.pubkey(), "solana wallet loaded for LP");

        let strategy = LpStrategy::new(
            lp_config.clone(),
            sol_config.rpc_url.clone(),
            Arc::new(wallet),
        );

        Ok(Box::new(strategy))
    }
}
