#![allow(missing_docs)]

mod cli;
mod logging;
mod lp_commands;
mod lp_strategy;
mod orchestrator;
mod telegram_bot;

use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use rust_decimal::Decimal;
use tokio::sync::RwLock;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

use cli::{Cli, Command, LpSubcommand, StrategyChoice};
use flowpilot_core::config::AppConfig;
use flowpilot_core::types::Portfolio;
use orchestrator::Orchestrator;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Run {
            config,
            mode,
            strategy,
            resume,
            tui,
        } => {
            let actual_config = match config {
                Some(c) => c,
                None => match strategy {
                    StrategyChoice::Edge => "config/edge.toml".to_string(),
                    StrategyChoice::Grid => "config/grid.toml".to_string(),
                    StrategyChoice::Arb => "config/arb.toml".to_string(),
                    StrategyChoice::Lp => "config/lp.toml".to_string(),
                    StrategyChoice::Dca => "config/dca.toml".to_string(),
                    StrategyChoice::Alpha => "config/alpha.toml".to_string(),
                    StrategyChoice::FundingArb => "config/funding-arb.toml".to_string(),
                    StrategyChoice::All => "config/default.toml".to_string(),
                },
            };

            let mut app_config = AppConfig::load(&actual_config)?;

            // CLI --mode overrides config file mode. Always sync paper_mode.
            match mode {
                cli::RunMode::Paper => {
                    app_config.mode = flowpilot_core::config::TradingMode::Paper;
                }
                cli::RunMode::Live => {
                    app_config.mode = flowpilot_core::config::TradingMode::Live;
                }
            }
            app_config.sync_paper_mode();

            // Initialize logging — TUI mode routes logs to stderr so they don't
            // interfere with the terminal UI; normal mode uses colored output.
            let filter = EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(&app_config.log_level));
            if tui {
                tracing_subscriber::registry()
                    .with(filter)
                    .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
                    .init();
            } else {
                tracing_subscriber::registry()
                    .with(filter)
                    .with(logging::edge_log_layer())
                    .init();
            }

            // Startup banner
            tracing::info!(
                mode = ?app_config.mode,
                config_path = %actual_config,
                "flowpilot starting"
            );
            log_startup_banner(&app_config);

            // Ensure data directory exists for SQLite
            let db_dir = std::path::Path::new(&app_config.db_path)
                .parent()
                .unwrap_or(std::path::Path::new("."));
            std::fs::create_dir_all(db_dir)?;

            // Default: start fresh. --resume to continue from existing state.
            if !resume {
                backup_state_files(&app_config)?;
            }

            let mut orchestrator = Orchestrator::new(app_config, strategy);
            orchestrator.set_config_path(std::path::PathBuf::from(&actual_config));
            if tui {
                orchestrator.set_tui_mode(true);
            }
            orchestrator.run().await?;
        }

        Command::Status { db } => {
            fmt().with_target(false).with_ansi(true).init();
            run_status(&db)?;
        }

        Command::Backtest { config, prices } => {
            fmt().with_target(false).with_ansi(true).init();
            run_backtest(&config, &prices)?;
        }

        Command::Lp { subcommand } => {
            fmt().with_target(false).with_ansi(true).init();
            run_lp_command(subcommand).await?;
        }

        Command::Bot => {
            let app_config = AppConfig::load("config/default.toml")?;

            let filter = EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(&app_config.log_level));
            fmt()
                .with_env_filter(filter)
                .with_target(true)
                .with_thread_ids(false)
                .with_ansi(true)
                .init();

            tracing::info!("starting Telegram bot mode");
            telegram_bot::run_bot(app_config).await?;
        }

        Command::Server {
            host,
            port,
            config,
            cors,
        } => {
            let app_config = AppConfig::load(&config)?;

            let filter = EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(&app_config.log_level));
            fmt()
                .with_env_filter(filter)
                .with_target(true)
                .with_thread_ids(false)
                .with_ansi(true)
                .init();

            tracing::info!(host = %host, port = %port, "starting web server");

            // Get Solana config or use defaults for read-only mode
            let solana_config = app_config.solana.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "Solana config required for web server. Add [solana] section to config."
                )
            })?;

            // Load wallet from keypair file
            let wallet = flowpilot_solana::Wallet::from_file(&solana_config.keypair_path)?;
            let wallet_address = wallet.pubkey().to_string();

            tracing::info!(wallet = %wallet_address, "wallet loaded");

            // Create MultiProtocolClient for LP operations
            let protocol_client = Arc::new(flowpilot_lp::MultiProtocolClient::with_orca(
                &solana_config.rpc_url,
            ));

            // Create handlers
            let lp_handler = flowpilot_api::LiveLpHandler::new(protocol_client, wallet_address);

            let grid_handler = flowpilot_api::LiveGridHandler::with_defaults();

            let arb_handler = flowpilot_api::LiveArbHandler::with_defaults();

            let risk_handler = flowpilot_api::SimpleRiskHandler::with_defaults();

            let portfolio = Arc::new(RwLock::new(Portfolio::new()));
            let status_handler = flowpilot_api::LiveStatusHandler::minimal(portfolio);

            // Create command bus
            let command_bus = flowpilot_api::FlowpilotCommandBus::new(
                lp_handler,
                grid_handler,
                arb_handler,
                risk_handler,
                status_handler,
            );

            // Get web config, using CLI args as overrides
            let web_config = app_config.web.as_ref();
            let jwt_secret = web_config
                .and_then(|c| c.jwt_secret.clone())
                .unwrap_or_else(|| "change-me-in-production".to_string());
            let token_expiry = web_config.map(|c| c.token_expiry_secs).unwrap_or(3600);
            // CLI cors flag takes precedence
            let cors_enabled = cors;

            // Create web server config
            let server_config = flowpilot_web::WebServerConfig {
                host: host.clone(),
                port,
                jwt_secret,
                token_expiry_secs: token_expiry,
                cors_enabled,
            };

            // Create and run web server
            let server = flowpilot_web::WebServer::new(server_config, command_bus);
            server.run().await?;
        }

        Command::Export {
            format,
            output,
            from,
            to,
            db,
        } => {
            fmt().with_target(false).with_ansi(true).init();
            run_export(&db, &format, &output, from.as_deref(), to.as_deref())?;
        }

        Command::Metrics { strategy, db } => {
            fmt().with_target(false).with_ansi(true).init();
            run_metrics(&db, strategy.as_deref())?;
        }

        Command::TaxReport {
            year,
            method,
            output,
            db,
        } => {
            fmt().with_target(false).with_ansi(true).init();
            run_tax_report(&db, year, &method, &output)?;
        }

        Command::Cleanup {
            config,
            sell,
            force,
        } => {
            fmt().with_target(false).with_ansi(true).init();
            run_cleanup(&config, sell, force).await?;
        }

        Command::Reset { strategy, config } => {
            fmt().with_target(false).with_ansi(true).init();
            run_reset(strategy, &config)?;
        }

        Command::EdgeStatus { config } => {
            fmt().with_target(false).with_ansi(false).init();
            run_edge_status(&config)?;
        }
    }

    Ok(())
}

/// Print a startup summary with enabled strategies, risk limits, and notification status.
fn log_startup_banner(config: &AppConfig) {
    tracing::info!("--- startup summary ---");

    if let Some(ref grid) = config.grid
        && grid.enabled
    {
        tracing::info!(
            pair = %grid.pair,
            range = %format!("{}..{}", grid.lower_price, grid.upper_price),
            levels = grid.grid_count,
            investment = %grid.total_investment_usd,
            "strategy enabled: grid"
        );
    }
    if let Some(ref arb) = config.arb
        && arb.enabled
    {
        tracing::info!(
            pairs = ?arb.token_pairs,
            min_profit_bps = arb.min_profit_bps,
            "strategy enabled: arb"
        );
    }
    if let Some(ref lp) = config.lp
        && lp.enabled
    {
        tracing::info!(
            pool = %lp.pool_address,
            dex = ?lp.dex,
            "strategy enabled: lp"
        );
    }
    if let Some(ref dca) = config.dca
        && dca.enabled
    {
        tracing::info!(
            pair = %dca.pair,
            purchase_amount = %dca.purchase_amount_usd,
            interval_secs = dca.interval_secs,
            total_budget = %dca.seed_budget_usd,
            "strategy enabled: dca"
        );
    }

    if let Some(ref alpha) = config.alpha
        && alpha.enabled
    {
        tracing::info!(
            budget = %alpha.seed_budget_usd,
            position_size = %alpha.position_size_usd,
            max_positions = alpha.max_positions,
            scan_interval = alpha.scan_interval_secs,
            "strategy enabled: alpha"
        );
    }

    tracing::info!(
        max_drawdown_pct = %config.risk.max_drawdown_pct,
        daily_loss_limit = %config.risk.daily_loss_limit_usd,
        max_open_orders = config.risk.max_open_orders,
        "risk limits"
    );

    if config.telegram.is_some() {
        tracing::info!("telegram notifications: enabled");
    } else {
        tracing::info!("telegram notifications: disabled");
    }

    tracing::info!("--- end summary ---");
}

/// Open the trade database and print a P&L summary.
fn run_status(db_path: &str) -> anyhow::Result<()> {
    let store = flowpilot_pnl::persistence::TradeStore::open(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open database at {}: {}", db_path, e))?;

    let total_trades = store
        .trade_count()
        .map_err(|e| anyhow::anyhow!("failed to query trades: {}", e))?;

    let mut tracker = flowpilot_pnl::tracker::PnlTracker::new();

    for strategy in &["grid", "arb", "lp"] {
        let trades = store
            .trades_by_strategy(strategy)
            .map_err(|e| anyhow::anyhow!("failed to load {} trades: {}", strategy, e))?;
        for trade in &trades {
            tracker.record_trade(trade);
        }
    }

    let win_rate = if tracker.winning_trades() + tracker.losing_trades() > 0 {
        Decimal::from(tracker.winning_trades())
            / Decimal::from(tracker.winning_trades() + tracker.losing_trades())
            * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    println!("=== flowpilot status ===");
    println!("Database:      {}", db_path);
    println!("Total trades:  {}", total_trades);
    println!("Realized P&L:  {}", tracker.realized_pnl());
    println!("Fees paid:     {}", tracker.total_fees());
    println!("Win rate:      {}%", win_rate.round_dp(2));
    println!("  Wins:        {}", tracker.winning_trades());
    println!("  Losses:      {}", tracker.losing_trades());

    Ok(())
}

/// Read a CSV of historical prices and run a grid backtest.
fn run_backtest(config_path: &str, prices_path: &str) -> anyhow::Result<()> {
    let app_config = AppConfig::load(config_path)?;
    let grid_config = app_config.grid.ok_or_else(|| {
        anyhow::anyhow!("config has no [grid] section; backtest requires grid config")
    })?;

    let csv_content = std::fs::read_to_string(prices_path)
        .map_err(|e| anyhow::anyhow!("failed to read prices CSV {}: {}", prices_path, e))?;

    let pair = flowpilot_core::types::TradePair::new(
        grid_config.pair.split('/').next().unwrap_or("BASE"),
        grid_config.pair.split('/').nth(1).unwrap_or("QUOTE"),
    );

    let mut prices = Vec::new();
    for (line_num, line) in csv_content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("timestamp") {
            continue;
        }
        let parts: Vec<&str> = line.splitn(2, ',').collect();
        if parts.len() < 2 {
            anyhow::bail!(
                "line {}: expected 'timestamp,price', got '{}'",
                line_num + 1,
                line
            );
        }
        let price: Decimal = parts[1].trim().parse().map_err(|e| {
            anyhow::anyhow!(
                "line {}: invalid price '{}': {}",
                line_num + 1,
                parts[1].trim(),
                e
            )
        })?;

        let ts = chrono::DateTime::parse_from_rfc3339(parts[0].trim())
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .unwrap_or_else(|_| chrono::Utc::now());

        prices.push(flowpilot_core::types::TickerPrice {
            pair: pair.clone(),
            bid: price,
            ask: price,
            last: price,
            timestamp: ts,
        });
    }

    if prices.is_empty() {
        anyhow::bail!("no price data found in {}", prices_path);
    }

    println!(
        "Running backtest: {} price ticks, pair {}",
        prices.len(),
        grid_config.pair
    );
    let result = flowpilot_grid::backtest::run_backtest(&grid_config, &prices);

    println!("=== backtest results ===");
    println!("Total P&L:           {}", result.total_pnl);
    println!("Round trips:         {}", result.total_round_trips);
    println!("Buy fills:           {}", result.total_buy_fills);
    println!("Sell fills:          {}", result.total_sell_fills);
    println!("Max unrealized loss: {}", result.max_unrealized_loss);
    println!("Final holdings:      {}", result.final_holdings_value);

    Ok(())
}

/// Execute an LP subcommand.
async fn run_lp_command(subcommand: LpSubcommand) -> anyhow::Result<()> {
    let app_config = AppConfig::load("config/default.toml")?;
    lp_commands::execute(subcommand, &app_config).await
}

/// Export trade history to CSV or JSON.
fn run_export(
    db_path: &str,
    format: &str,
    output: &std::path::Path,
    from: Option<&str>,
    to: Option<&str>,
) -> anyhow::Result<()> {
    use flowpilot_analytics::{TradeExporter, export::ExportFormat};

    let store = flowpilot_pnl::persistence::TradeStore::open(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open database at {}: {}", db_path, e))?;

    // Load all trades
    let mut all_trades = Vec::new();
    for strategy in &["grid", "arb", "lp", "dca"] {
        let trades = store
            .trades_by_strategy(strategy)
            .map_err(|e| anyhow::anyhow!("failed to load {} trades: {}", strategy, e))?;
        all_trades.extend(trades);
    }

    // Sort by timestamp
    all_trades.sort_by_key(|t| t.timestamp);

    // Filter by date range if specified
    let trades: Vec<_> = all_trades
        .into_iter()
        .filter(|t| {
            if let Some(from_str) = from
                && let Ok(from_date) = chrono::NaiveDate::parse_from_str(from_str, "%Y-%m-%d")
                && t.timestamp.date_naive() < from_date
            {
                return false;
            }
            if let Some(to_str) = to
                && let Ok(to_date) = chrono::NaiveDate::parse_from_str(to_str, "%Y-%m-%d")
                && t.timestamp.date_naive() > to_date
            {
                return false;
            }
            true
        })
        .collect();

    let export_format = match format.to_lowercase().as_str() {
        "json" => ExportFormat::Json,
        "json-pretty" => ExportFormat::JsonPretty,
        _ => ExportFormat::Csv,
    };

    let mut file = std::fs::File::create(output)
        .map_err(|e| anyhow::anyhow!("failed to create output file {}: {}", output.display(), e))?;

    TradeExporter::export_trades(&trades, &mut file, export_format)
        .map_err(|e| anyhow::anyhow!("export failed: {}", e))?;

    println!("Exported {} trades to {}", trades.len(), output.display());
    Ok(())
}

/// Display performance metrics.
fn run_metrics(db_path: &str, strategy_filter: Option<&str>) -> anyhow::Result<()> {
    let store = flowpilot_pnl::persistence::TradeStore::open(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open database at {}: {}", db_path, e))?;

    // Load trades based on filter
    let strategies: Vec<&str> = if let Some(s) = strategy_filter {
        vec![s]
    } else {
        vec!["grid", "arb", "lp", "dca"]
    };

    let mut all_trades = Vec::new();
    for strategy in &strategies {
        let trades = store
            .trades_by_strategy(strategy)
            .map_err(|e| anyhow::anyhow!("failed to load {} trades: {}", strategy, e))?;
        all_trades.extend(trades);
    }

    if all_trades.is_empty() {
        println!("No trades found for the specified criteria.");
        return Ok(());
    }

    // Sort by timestamp
    all_trades.sort_by_key(|t| t.timestamp);

    // Calculate basic metrics from trades
    let mut total_pnl = Decimal::ZERO;
    let mut total_fees = Decimal::ZERO;
    let mut winning_trades = 0u32;
    let mut losing_trades = 0u32;
    let mut gross_profit = Decimal::ZERO;
    let mut gross_loss = Decimal::ZERO;
    let mut largest_win = Decimal::ZERO;
    let mut largest_loss = Decimal::ZERO;

    for trade in &all_trades {
        let pnl = trade.notional() - trade.fee;
        total_fees += trade.fee;

        if pnl > Decimal::ZERO {
            winning_trades += 1;
            gross_profit += pnl;
            if pnl > largest_win {
                largest_win = pnl;
            }
        } else {
            losing_trades += 1;
            gross_loss += pnl.abs();
            if pnl.abs() > largest_loss {
                largest_loss = pnl.abs();
            }
        }
        total_pnl += pnl;
    }

    let total_trades = all_trades.len() as u32;
    let win_rate = if total_trades > 0 {
        Decimal::from(winning_trades) / Decimal::from(total_trades) * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    let profit_factor = if gross_loss > Decimal::ZERO {
        gross_profit / gross_loss
    } else if gross_profit > Decimal::ZERO {
        Decimal::from(100)
    } else {
        Decimal::ZERO
    };

    let avg_win = if winning_trades > 0 {
        gross_profit / Decimal::from(winning_trades)
    } else {
        Decimal::ZERO
    };

    let avg_loss = if losing_trades > 0 {
        gross_loss / Decimal::from(losing_trades)
    } else {
        Decimal::ZERO
    };

    let expectancy = if total_trades > 0 {
        total_pnl / Decimal::from(total_trades)
    } else {
        Decimal::ZERO
    };

    // Print metrics
    println!("=== Performance Metrics ===");
    if let Some(s) = strategy_filter {
        println!("Strategy:        {}", s);
    } else {
        println!("Strategy:        all");
    }
    println!("Total Trades:    {}", total_trades);
    println!("Winning Trades:  {}", winning_trades);
    println!("Losing Trades:   {}", losing_trades);
    println!("Win Rate:        {}%", win_rate.round_dp(2));
    println!();
    println!("Total P&L:       {}", total_pnl.round_dp(4));
    println!("Total Fees:      {}", total_fees.round_dp(4));
    println!("Gross Profit:    {}", gross_profit.round_dp(4));
    println!("Gross Loss:      {}", gross_loss.round_dp(4));
    println!();
    println!("Profit Factor:   {}", profit_factor.round_dp(2));
    println!("Expectancy:      {}", expectancy.round_dp(4));
    println!("Avg Win:         {}", avg_win.round_dp(4));
    println!("Avg Loss:        {}", avg_loss.round_dp(4));
    println!("Largest Win:     {}", largest_win.round_dp(4));
    println!("Largest Loss:    {}", largest_loss.round_dp(4));

    if !all_trades.is_empty() {
        let first_trade = all_trades.first().unwrap();
        let last_trade = all_trades.last().unwrap();
        println!();
        println!(
            "Period:          {} to {}",
            first_trade.timestamp.format("%Y-%m-%d"),
            last_trade.timestamp.format("%Y-%m-%d")
        );
    }

    Ok(())
}

/// Backup state files for strategies so they start fresh.
/// Renames `edge_positions.json` → `edge_positions.json.bak.{timestamp}`.
fn backup_state_files(config: &AppConfig) -> anyhow::Result<()> {
    if let Some(ref edge_cfg) = config.edge {
        let path = std::path::Path::new(&edge_cfg.data_dir).join("edge_positions.json");
        if path.exists() {
            let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
            let backup = path.with_extension(format!("json.bak.{}", ts));
            std::fs::rename(&path, &backup)?;
            tracing::info!(
                backup = %backup.display(),
                "--fresh: backed up existing positions"
            );
        }
    }
    Ok(())
}

/// Reset strategy state by deleting the positions file.
fn run_reset(strategy: StrategyChoice, config_path: &str) -> anyhow::Result<()> {
    let app_config = AppConfig::load(config_path)?;

    match strategy {
        StrategyChoice::Edge => {
            let edge_cfg = app_config
                .edge
                .ok_or_else(|| anyhow::anyhow!("no [edge] section in config {}", config_path))?;
            let positions_file =
                std::path::Path::new(&edge_cfg.data_dir).join("edge_positions.json");

            if positions_file.exists() {
                // Count positions before deleting so we can report
                let contents = std::fs::read_to_string(&positions_file).unwrap_or_default();
                let count = contents.matches("\"id\"").count();
                std::fs::remove_file(&positions_file).map_err(|e| {
                    anyhow::anyhow!("failed to delete {}: {}", positions_file.display(), e)
                })?;
                println!(
                    "Reset edge strategy — deleted {} position(s) from {}",
                    count,
                    positions_file.display()
                );
            } else {
                println!(
                    "Nothing to reset — {} does not exist",
                    positions_file.display()
                );
            }
        }
        other => {
            anyhow::bail!("reset not implemented for strategy {:?}", other);
        }
    }

    Ok(())
}

/// Cancel all open trigger orders and optionally sell recovered tokens.
async fn run_cleanup(config_path: &str, sell: bool, force: bool) -> anyhow::Result<()> {
    let app_config = AppConfig::load(config_path)?;
    let edge_cfg = app_config
        .edge
        .ok_or_else(|| anyhow::anyhow!("no [edge] section in config {}", config_path))?;
    let solana_cfg = app_config
        .solana
        .ok_or_else(|| anyhow::anyhow!("no [solana] section in config"))?;

    let keypair = solana_sdk::signer::keypair::read_keypair_file(&solana_cfg.keypair_path)
        .map_err(|e| anyhow::anyhow!("failed to load Solana keypair: {e}"))?;
    let wallet_pubkey = solana_sdk::signer::Signer::pubkey(&keypair).to_string();
    let keypair = Arc::new(keypair);

    println!("=== flowpilot cleanup ===");
    println!("Wallet: {}", wallet_pubkey);

    // Load active position mints to skip (unless --force)
    let active_mints: std::collections::HashSet<String> = if force {
        std::collections::HashSet::new()
    } else {
        let mut pm = flowpilot_edge::EdgePositionManager::new(edge_cfg.clone());
        match pm.load() {
            Ok(()) => {
                let mints: std::collections::HashSet<String> =
                    pm.open_positions().iter().map(|p| p.mint.clone()).collect();
                if !mints.is_empty() {
                    println!(
                        "Protecting {} active position(s) (use --force to override):",
                        mints.len()
                    );
                    for m in &mints {
                        println!("  {}", m);
                    }
                }
                mints
            }
            Err(e) => {
                println!(
                    "Warning: could not load positions ({}), proceeding with full cleanup",
                    e
                );
                std::collections::HashSet::new()
            }
        }
    };

    // Phase 1: Cancel all open trigger orders
    let trigger_mgr = flowpilot_edge::EdgeTriggerManager::new(edge_cfg.clone(), keypair.clone());
    let open_orders = trigger_mgr.open_orders_raw().await?;

    if open_orders.is_empty() {
        println!("No open trigger orders found.");
    } else {
        println!(
            "Found {} open trigger orders. Cancelling...",
            open_orders.len()
        );
        for (i, (order_key, input_mint)) in open_orders.iter().enumerate() {
            if active_mints.contains(input_mint) {
                println!(
                    "  [{}/{}] Skipping {} (active position)",
                    i + 1,
                    open_orders.len(),
                    &order_key[..12]
                );
                continue;
            }
            print!(
                "  [{}/{}] Cancelling {}... ",
                i + 1,
                open_orders.len(),
                &order_key[..12]
            );
            match trigger_mgr.cancel_order_raw(order_key).await {
                Ok(()) => println!("OK"),
                Err(e) => {
                    // Cancel may report failure even when it succeeds on-chain
                    println!("reported error (may have succeeded): {}", e);
                }
            }
            // Small delay between cancels to avoid rate limits
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        // Wait for cancels to settle on-chain
        println!("Waiting 5s for cancellations to settle...");
        tokio::time::sleep(Duration::from_secs(5)).await;
    }

    if !sell {
        println!("\nDone. Use --sell to also sell recovered tokens for USDC.");
        return Ok(());
    }

    // Phase 2: Sell all non-USDC/SOL token balances via Jupiter Ultra
    println!("\nPhase 2: Selling token balances...");
    let executor = flowpilot_edge::EdgeExecutor::new(edge_cfg, keypair);

    let http = reqwest::Client::new();
    let rpc_url = &solana_cfg.rpc_url;
    let usdc_mint = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    // Query Token-2022 and SPL token accounts via RPC
    let mut all_tokens: Vec<(String, u64, String)> = Vec::new();
    for program_id in [
        "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
        "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
    ] {
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getTokenAccountsByOwner",
            "params": [
                wallet_pubkey,
                {"programId": program_id},
                {"encoding": "jsonParsed"}
            ]
        });

        let resp: serde_json::Value = http.post(rpc_url).json(&body).send().await?.json().await?;

        if let Some(accounts) = resp.pointer("/result/value").and_then(|v| v.as_array()) {
            for acct in accounts {
                let info = match acct.pointer("/account/data/parsed/info") {
                    Some(i) => i,
                    None => continue,
                };
                let mint = info.get("mint").and_then(|v| v.as_str()).unwrap_or("");
                if mint == usdc_mint
                    || mint == "So11111111111111111111111111111111111111112"
                    || mint.is_empty()
                {
                    continue;
                }
                let raw_str = info
                    .pointer("/tokenAmount/amount")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0");
                let ui_str = info
                    .pointer("/tokenAmount/uiAmountString")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0");
                let raw: u64 = raw_str.parse().unwrap_or(0);
                if raw > 0 {
                    all_tokens.push((mint.to_string(), raw, ui_str.to_string()));
                }
            }
        }
    }

    let mut sold_count = 0u32;
    let mut total_usdc_recovered = 0f64;

    for (mint, raw_amount, ui_amount) in &all_tokens {
        if active_mints.contains(mint) {
            println!(
                "  Skipping {} of {} (active position)",
                ui_amount,
                &mint[..12.min(mint.len())]
            );
            continue;
        }
        print!(
            "  Selling {} of {}... ",
            ui_amount,
            &mint[..12.min(mint.len())]
        );
        let order = flowpilot_solana::swap::SwapOrder {
            input_mint: mint.clone(),
            output_mint: usdc_mint.to_string(),
            amount_lamports: *raw_amount,
            slippage_bps: Some(500), // 5% slippage for cleanup
            output_decimals: None,
            input_decimals: None,
            pool_liquidity_usd: None,
        };

        match flowpilot_edge::types::SwapExecutor::execute_swap(&executor, &order).await {
            Ok(result) => {
                let out_usdc: f64 = result.out_amount.parse().unwrap_or(0.0) / 1_000_000.0;
                println!(
                    "OK → ${:.4} USDC (tx: {})",
                    out_usdc,
                    &result.signature[..12.min(result.signature.len())]
                );
                total_usdc_recovered += out_usdc;
                sold_count += 1;
            }
            Err(e) => {
                println!("FAILED: {e}");
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    println!("\n=== Cleanup Summary ===");
    println!("Orders cancelled: {}", open_orders.len());
    println!("Tokens sold: {sold_count}");
    println!("USDC recovered: ${total_usdc_recovered:.4}");

    Ok(())
}

/// Load edge position state from disk and print a formatted summary.
fn run_edge_status(config_path: &str) -> anyhow::Result<()> {
    let app_config = AppConfig::load(config_path)?;
    let edge_cfg = app_config
        .edge
        .ok_or_else(|| anyhow::anyhow!("no [edge] section in config {}", config_path))?;

    let positions_file = std::path::Path::new(&edge_cfg.data_dir).join("edge_positions.json");

    if !positions_file.exists() {
        println!("No position data found ({})", positions_file.display());
        return Ok(());
    }

    let mut pm = flowpilot_edge::EdgePositionManager::new(edge_cfg.clone());
    pm.load()
        .map_err(|e| anyhow::anyhow!("failed to load positions: {}", e))?;

    let mode_str = match app_config.mode {
        flowpilot_core::config::TradingMode::Paper => "PAPER",
        flowpilot_core::config::TradingMode::Live => "LIVE",
    };

    let effective_budget = pm.effective_budget();
    let total_invested = pm.total_invested();
    let available = effective_budget - total_invested;
    let (realized_pnl, open_count, closed_count, win_rate) = pm.summary();

    println!("=== edge strategy status ({}) ===", mode_str);
    println!();
    println!("Budget");
    println!("  Effective:   ${:.2}", effective_budget);
    println!("  Invested:    ${:.2}", total_invested);
    println!("  Available:   ${:.2}", available);
    println!();

    let open = pm.open_positions();
    if open.is_empty() {
        println!("Open Positions: none");
    } else {
        println!(
            "Open Positions: {} / {}",
            open_count, edge_cfg.max_positions
        );
        println!(
            "  {:<12}  {:>10}  {:>8}  {:>6}  Source",
            "Symbol", "Entry $", "PnL %", "Age"
        );
        println!("  {}", "-".repeat(60));
        let now = chrono::Utc::now().timestamp();
        for pos in &open {
            let age_mins = (now - pos.opened_at) / 60;
            let age_str = if age_mins < 60 {
                format!("{}m", age_mins)
            } else {
                format!("{}h{}m", age_mins / 60, age_mins % 60)
            };
            let source = pos
                .source_tag
                .as_deref()
                .unwrap_or("-")
                .chars()
                .take(20)
                .collect::<String>();
            println!(
                "  {:<12}  {:>10.4}  {:>7.1}%  {:>6}  {}",
                pos.symbol, pos.entry_amount_usd, pos.pnl_pct, age_str, source,
            );
        }
    }

    println!();
    println!("Closed Trades");
    println!("  Count:       {}", closed_count);
    println!("  Win rate:    {:.1}%", win_rate * 100.0);
    println!("  Realized P&L: ${:+.4}", realized_pnl);

    Ok(())
}

/// Generate a tax report for the specified year.
fn run_tax_report(
    db_path: &str,
    year: i32,
    method: &str,
    output: &std::path::Path,
) -> anyhow::Result<()> {
    use flowpilot_analytics::{TaxCalculator, TaxMethod, TradeExporter};
    use flowpilot_core::types::OrderSide;

    let tax_method = match method.to_lowercase().as_str() {
        "lifo" => TaxMethod::Lifo,
        "hifo" => TaxMethod::Hifo,
        _ => TaxMethod::Fifo,
    };

    let store = flowpilot_pnl::persistence::TradeStore::open(db_path)
        .map_err(|e| anyhow::anyhow!("failed to open database at {}: {}", db_path, e))?;

    // Load all trades
    let mut all_trades = Vec::new();
    for strategy in &["grid", "arb", "lp", "dca"] {
        let trades = store
            .trades_by_strategy(strategy)
            .map_err(|e| anyhow::anyhow!("failed to load {} trades: {}", strategy, e))?;
        all_trades.extend(trades);
    }

    // Sort by timestamp
    all_trades.sort_by_key(|t| t.timestamp);

    // Process trades through tax calculator
    let mut calculator = TaxCalculator::new(tax_method);

    for trade in &all_trades {
        let asset = &trade.pair.base;

        match trade.side {
            OrderSide::Buy => {
                calculator.record_acquisition(
                    asset,
                    trade.quantity,
                    trade.price,
                    trade.fee,
                    trade.timestamp,
                    &trade.strategy,
                    Some(trade.id.clone()),
                );
            }
            OrderSide::Sell => {
                if let Err(e) = calculator.record_disposal(
                    asset,
                    trade.quantity,
                    trade.price,
                    trade.fee,
                    trade.timestamp,
                    Some(trade.id.clone()),
                ) {
                    tracing::warn!(
                        trade_id = %trade.id,
                        error = %e,
                        "skipping disposal (insufficient lots)"
                    );
                }
            }
        }
    }

    // Generate report for the specified year
    let report = calculator.generate_tax_report(year);

    // Export to Form 8949 CSV
    let mut file = std::fs::File::create(output)
        .map_err(|e| anyhow::anyhow!("failed to create output file {}: {}", output.display(), e))?;

    TradeExporter::export_form_8949(&report, &mut file)
        .map_err(|e| anyhow::anyhow!("export failed: {}", e))?;

    // Print summary
    println!("=== Tax Report {} ===", year);
    println!("Method:              {:?}", tax_method);
    println!("Disposals:           {}", report.disposals.len());
    println!();
    println!(
        "Short-Term Gains:    {}",
        report.short_term_gains.round_dp(2)
    );
    println!(
        "Short-Term Losses:   {}",
        report.short_term_losses.round_dp(2)
    );
    println!(
        "Long-Term Gains:     {}",
        report.long_term_gains.round_dp(2)
    );
    println!(
        "Long-Term Losses:    {}",
        report.long_term_losses.round_dp(2)
    );
    println!();
    println!("Net Gain/Loss:       {}", report.net_gain.round_dp(2));
    println!();
    println!("Form 8949 exported to: {}", output.display());

    Ok(())
}
