//! Interactive Telegram bot for flowpilot commands.
//!
//! Handles /lp and /edge commands via Telegram for remote management.

use std::sync::Arc;

/// Escape HTML special characters for Telegram HTML parse mode.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

use rust_decimal::Decimal;
use teloxide::prelude::*;
use teloxide::types::ParseMode;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info};

use flowpilot_core::config::AppConfig;
use flowpilot_edge::{EdgeCommand, EdgeStatusSnapshot};
use flowpilot_lp::{
    ILMetrics, LpCommand, OrcaClient, PositionReader, format_invalid_command, format_lp_help,
    format_lp_pools, format_lp_position, format_lp_status, format_position_not_found,
    parse_lp_command,
};
use flowpilot_solana::Wallet;

/// Run the Telegram bot in interactive mode.
pub async fn run_bot(config: AppConfig) -> anyhow::Result<()> {
    let tg_config = config
        .telegram
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Telegram bot requires [telegram] config section"))?;

    let sol_config = config.solana.as_ref().ok_or_else(|| {
        anyhow::anyhow!("Telegram bot requires [solana] config section for LP commands")
    })?;

    // Create clients using RPC URL from config
    let orca_client = Arc::new(OrcaClient::new(&sol_config.rpc_url));
    let wallet = Arc::new(
        Wallet::from_file(&sol_config.keypair_path)
            .map_err(|e| anyhow::anyhow!("failed to load wallet: {}", e))?,
    );

    info!(
        wallet = %wallet.pubkey(),
        "Telegram bot starting with wallet"
    );

    let bot = Bot::new(&tg_config.bot_token);

    // Create message handler
    let handler = Update::filter_message()
        .branch(dptree::filter(|msg: Message| msg.text().is_some()).endpoint(handle_message));

    // Pass dependencies to handler
    let deps = dptree::deps![orca_client, wallet];

    Dispatcher::builder(bot, handler)
        .dependencies(deps)
        .enable_ctrlc_handler()
        .build()
        .dispatch()
        .await;

    Ok(())
}

/// Handle incoming Telegram messages.
async fn handle_message(
    bot: Bot,
    msg: Message,
    orca_client: Arc<OrcaClient>,
    wallet: Arc<Wallet>,
) -> ResponseResult<()> {
    let text = match msg.text() {
        Some(t) => t,
        None => return Ok(()),
    };

    // Only respond to /lp commands
    if !text.starts_with("/lp") {
        return Ok(());
    }

    // Strip the /lp prefix
    let args = text.strip_prefix("/lp").unwrap_or("").trim();

    let (command, arg) = parse_lp_command(args);

    let response = match command {
        LpCommand::Status => handle_status(&orca_client, &wallet).await,
        LpCommand::Position => match arg {
            Some(id) => handle_position(&orca_client, &id).await,
            None => "Usage: /lp position <position_id>".to_string(),
        },
        LpCommand::Pools => handle_pools(&orca_client, &wallet).await,
        LpCommand::Help => format_lp_help(),
        LpCommand::Open => {
            "Position opening via Telegram coming soon.\nUse CLI: flowpilot lp open".to_string()
        }
        LpCommand::Close => {
            "Position closing via Telegram coming soon.\nUse CLI: flowpilot lp close".to_string()
        }
        LpCommand::Collect => {
            "Fee collection via Telegram coming soon.\nUse CLI: flowpilot lp collect".to_string()
        }
        LpCommand::Rebalance => {
            "Rebalancing via Telegram coming soon.\nUse CLI: flowpilot lp rebalance".to_string()
        }
        LpCommand::Auto => "Auto-rebalancing toggle coming soon.".to_string(),
        LpCommand::ExitConfirm => {
            "Usage: /lp exit confirm <position_id>\nConfirms auto-exit for a position.".to_string()
        }
        LpCommand::ExitReject => {
            "Usage: /lp exit reject <position_id>\nRejects auto-exit for a position.".to_string()
        }
        LpCommand::ExitPending => {
            "Use /lp status to see positions with pending auto-exit.".to_string()
        }
        LpCommand::Unknown => format_invalid_command(args),
    };

    // Send response (truncate if too long for Telegram)
    let response = if response.len() > 4000 {
        format!("{}...\n\n(truncated)", &response[..4000])
    } else {
        response
    };

    if let Err(e) = bot.send_message(msg.chat.id, &response).await {
        error!(error = %e, "failed to send Telegram message");
    }

    Ok(())
}

/// Handle /lp status command.
async fn handle_status(orca_client: &OrcaClient, wallet: &Wallet) -> String {
    let wallet_addr = wallet.pubkey().to_string();

    let positions = match orca_client.positions_for_wallet(&wallet_addr).await {
        Ok(p) => p,
        Err(e) => return format!("Error fetching positions: {}", e),
    };

    if positions.is_empty() {
        return "No active LP positions found.".to_string();
    }

    let mut position_data = Vec::new();
    for position in &positions {
        let pool = match orca_client.pool_state(&position.pool_address).await {
            Ok(p) => p,
            Err(e) => {
                error!(pool = %position.pool_address, error = %e, "failed to fetch pool");
                continue;
            }
        };

        let in_range = position.is_in_range(pool.current_tick);
        let metrics = ILMetrics::calculate(position, pool.current_price, in_range);
        position_data.push((position.clone(), pool, metrics));
    }

    format_lp_status(&position_data)
}

/// Handle /lp position command.
async fn handle_position(orca_client: &OrcaClient, position_id: &str) -> String {
    let position = match orca_client.position(position_id).await {
        Ok(p) => p,
        Err(_) => return format_position_not_found(position_id),
    };

    let pool = match orca_client.pool_state(&position.pool_address).await {
        Ok(p) => p,
        Err(e) => return format!("Error fetching pool: {}", e),
    };

    let in_range = position.is_in_range(pool.current_tick);
    let metrics = ILMetrics::calculate(&position, pool.current_price, in_range);

    format_lp_position(&position, &pool, &metrics)
}

/// Handle /lp pools command.
async fn handle_pools(orca_client: &OrcaClient, wallet: &Wallet) -> String {
    let wallet_addr = wallet.pubkey().to_string();

    let positions = match orca_client.positions_for_wallet(&wallet_addr).await {
        Ok(p) => p,
        Err(e) => return format!("Error fetching positions: {}", e),
    };

    let mut pool_addresses: Vec<String> =
        positions.iter().map(|p| p.pool_address.clone()).collect();
    pool_addresses.sort();
    pool_addresses.dedup();

    if pool_addresses.is_empty() {
        return "No pools found.".to_string();
    }

    let mut pools = Vec::new();
    for addr in &pool_addresses {
        if let Ok(pool) = orca_client.pool_state(addr).await {
            pools.push(pool);
        }
    }

    format_lp_pools(&pools)
}

// ── Edge command listener ──

/// Spawn a Telegram polling task that listens for /edge commands and routes them
/// to the running EdgeStrategy via the provided mpsc channel.
///
/// This runs alongside the strategy (not as a standalone bot) and is spawned from
/// the orchestrator when edge strategy + telegram are both configured.
pub fn spawn_edge_command_listener(
    bot_token: String,
    chat_id: i64,
    command_tx: mpsc::UnboundedSender<EdgeCommand>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let bot = Bot::new(&bot_token);
        info!("edge Telegram command listener started");

        let tx = Arc::new(command_tx);
        let expected_chat_id = ChatId(chat_id);

        let handler = Update::filter_message().branch(
            dptree::filter(|msg: Message| msg.text().is_some()).endpoint(handle_edge_message),
        );

        let deps = dptree::deps![tx, expected_chat_id];

        Dispatcher::builder(bot, handler)
            .dependencies(deps)
            .enable_ctrlc_handler()
            .build()
            .dispatch()
            .await;
    })
}

/// Handle incoming /edge messages.
async fn handle_edge_message(
    bot: Bot,
    msg: Message,
    command_tx: Arc<mpsc::UnboundedSender<EdgeCommand>>,
    expected_chat_id: ChatId,
) -> ResponseResult<()> {
    let text = match msg.text() {
        Some(t) => t,
        None => return Ok(()),
    };

    // Log ALL incoming messages for debugging (at debug level)
    debug!(
        chat_id = msg.chat.id.0,
        expected_chat_id = expected_chat_id.0,
        text = %text,
        "telegram message received"
    );

    // Only respond in the configured chat
    if msg.chat.id != expected_chat_id {
        debug!(
            got = msg.chat.id.0,
            expected = expected_chat_id.0,
            "ignoring message from wrong chat"
        );
        return Ok(());
    }

    if !text.starts_with("/edge") {
        return Ok(());
    }

    let args = text.strip_prefix("/edge").unwrap_or("").trim();
    let parts: Vec<&str> = args.split_whitespace().collect();
    let subcommand = parts.first().copied().unwrap_or("status");

    info!(subcommand = %subcommand, "processing /edge command");

    let response = match subcommand {
        "status" | "" => handle_edge_status(&command_tx).await,
        "close" => {
            let target = parts.get(1).copied().unwrap_or("");
            if target.eq_ignore_ascii_case("all") {
                let _ = command_tx.send(EdgeCommand::CloseAll);
                "Closing all positions...".to_string()
            } else if target.is_empty() {
                "Usage: /edge close &lt;symbol&gt; or /edge close all".to_string()
            } else {
                let _ = command_tx.send(EdgeCommand::CloseBySymbol(target.to_string()));
                format!("Closing {}...", html_escape(target))
            }
        }
        "pause" => {
            let _ = command_tx.send(EdgeCommand::Pause);
            "Pausing new entries... (exits still active)".to_string()
        }
        "resume" => {
            let _ = command_tx.send(EdgeCommand::Resume);
            "Resuming full operation...".to_string()
        }
        "config" => handle_edge_config(&command_tx).await,
        "gas" => handle_edge_gas(&command_tx).await,
        "stats" => handle_edge_stats(&command_tx).await,
        "wallets" => handle_edge_wallets(&command_tx).await,
        "reset" => {
            let _ = command_tx.send(EdgeCommand::Reset);
            "Resetting positions and PnL...".to_string()
        }
        "position" => {
            let sym = parts.get(1).copied().unwrap_or("");
            if sym.is_empty() {
                "Usage: /edge position &lt;SYMBOL&gt;".to_string()
            } else {
                handle_edge_position_detail(&command_tx, sym).await
            }
        }
        "rejections" => {
            let n: usize = parts
                .get(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(5)
                .min(20);
            handle_edge_rejections(&command_tx, n).await
        }
        "help" => format_edge_help(),
        _ => format!(
            "Unknown command '{}'. Use /edge help.",
            html_escape(subcommand)
        ),
    };

    let response = if response.len() > 4000 {
        format!("{}...\n\n(truncated)", &response[..4000])
    } else {
        response
    };

    if let Err(e) = bot
        .send_message(msg.chat.id, &response)
        .parse_mode(ParseMode::Html)
        .await
    {
        error!(error = %e, "failed to send edge Telegram message");
    }

    Ok(())
}

/// Query edge strategy status via oneshot channel.
async fn handle_edge_status(tx: &mpsc::UnboundedSender<EdgeCommand>) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx.send(EdgeCommand::Status(reply_tx)).is_err() {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(snap)) => format_edge_status(&snap),
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for edge status.".to_string(),
    }
}

/// Query edge config via oneshot channel.
async fn handle_edge_config(tx: &mpsc::UnboundedSender<EdgeCommand>) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx.send(EdgeCommand::Config(reply_tx)).is_err() {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for config.".to_string(),
    }
}

/// Query gas balance via oneshot channel.
async fn handle_edge_gas(tx: &mpsc::UnboundedSender<EdgeCommand>) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx.send(EdgeCommand::GasCheck(reply_tx)).is_err() {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for gas check.".to_string(),
    }
}

/// Query analytics stats via oneshot channel.
async fn handle_edge_stats(tx: &mpsc::UnboundedSender<EdgeCommand>) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx.send(EdgeCommand::Stats(reply_tx)).is_err() {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for stats.".to_string(),
    }
}

/// Query wallet rankings via oneshot channel.
async fn handle_edge_wallets(tx: &mpsc::UnboundedSender<EdgeCommand>) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx.send(EdgeCommand::Wallets(reply_tx)).is_err() {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for wallet rankings.".to_string(),
    }
}

/// Format the edge status snapshot for Telegram (HTML).
fn format_edge_status(snap: &EdgeStatusSnapshot) -> String {
    let mode = &snap.mode;
    let status = if snap.paused { "PAUSED" } else { mode.as_str() };

    let uptime_secs = snap.session_uptime_secs;
    let uptime_str = if uptime_secs >= 3600 {
        format!("{}h{}m", uptime_secs / 3600, (uptime_secs % 3600) / 60)
    } else {
        format!("{}m", uptime_secs / 60)
    };

    let pnl_sign = if snap.realized_pnl >= Decimal::ZERO {
        "+"
    } else {
        ""
    };
    let wins = (snap.win_rate * snap.closed_count as f64).round() as usize;

    let mut out = format!(
        "<b>EDGE \u{00b7} {status}</b>  uptime {uptime}\n\n\
         Budget: <code>${budget}</code> \u{00b7} <code>${deployed}</code> deployed \u{00b7} <code>${free}</code> free\n\
         P&amp;L: <code>{pnl_s}${pnl:.2}</code> realized \u{00b7} {wr:.0}% win ({wins}/{total})\n\
         Drawdown: <code>{dd:.1}%</code> / {max_dd:.0}%\n",
        status = html_escape(status),
        uptime = uptime_str,
        budget = snap.effective_budget.round_dp(2),
        deployed = snap.total_invested.round_dp(2),
        free = snap.available_budget.round_dp(2),
        pnl_s = pnl_sign,
        pnl = snap.realized_pnl,
        wr = snap.win_rate * 100.0,
        wins = wins,
        total = snap.closed_count,
        dd = snap.drawdown_pct,
        max_dd = snap.max_drawdown_pct,
    );

    if snap.positions.is_empty() {
        out.push_str("\n<i>No open positions.</i>");
    } else {
        out.push_str(&format!("\n<b>Open ({})</b>\n<code>", snap.positions.len()));
        for p in &snap.positions {
            let pnl_sign = if p.pnl_pct >= Decimal::ZERO { "+" } else { "" };
            let held_secs = chrono::Utc::now().timestamp() - p.opened_at;
            let held = if held_secs >= 3600 {
                format!("{}h{}m", held_secs / 3600, (held_secs % 3600) / 60)
            } else {
                format!("{}m", held_secs / 60)
            };
            let source_short = if p.source_tag.starts_with("CopyTrade") {
                "copy"
            } else if p.source_tag == "PumpFunGraduated" {
                "grad"
            } else if p.source_tag == "BondingCurveEntry" {
                "curve"
            } else {
                "scan"
            };
            out.push_str(&format!(
                "{sym:<8} ${entry:.0}  {sign}{pnl:.1}%  {src}  {held}\n",
                sym = p.symbol,
                entry = p.entry_usd,
                sign = pnl_sign,
                pnl = p.pnl_pct,
                src = source_short,
                held = held,
            ));
        }
        out.push_str("</code>");
    }

    out
}

/// Query position detail via oneshot channel.
async fn handle_edge_position_detail(
    tx: &mpsc::UnboundedSender<EdgeCommand>,
    symbol: &str,
) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx
        .send(EdgeCommand::PositionDetail(symbol.to_uppercase(), reply_tx))
        .is_err()
    {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for position detail.".to_string(),
    }
}

/// Query last N entry rejections via oneshot channel.
async fn handle_edge_rejections(tx: &mpsc::UnboundedSender<EdgeCommand>, n: usize) -> String {
    let (reply_tx, reply_rx) = oneshot::channel();
    if tx.send(EdgeCommand::Rejections(n, reply_tx)).is_err() {
        return "Edge strategy not running.".to_string();
    }

    match tokio::time::timeout(std::time::Duration::from_secs(5), reply_rx).await {
        Ok(Ok(msg)) => msg,
        Ok(Err(_)) => "Edge strategy dropped the response.".to_string(),
        Err(_) => "Timed out waiting for rejections.".to_string(),
    }
}

/// Help text for /edge commands (HTML).
fn format_edge_help() -> String {
    "<b>Edge Commands</b>\n\n\
     <code>/edge              Portfolio overview\n\
/edge stats        Analytics + by-source breakdown\n\
/edge wallets      Wallet rankings + adaptive tiers\n\
/edge config       Active configuration\n\
/edge gas          SOL balance + runway\n\
/edge position SYMBOL  Detailed position view\n\
/edge rejections [N]   Last N entry rejections\n\
/edge close SYMBOL     Force-close position\n\
/edge close all        Force-close all\n\
/edge pause        Pause new entries\n\
/edge resume       Resume entries\n\
/edge reset        Reset state (after cleanup)</code>"
        .to_string()
}
