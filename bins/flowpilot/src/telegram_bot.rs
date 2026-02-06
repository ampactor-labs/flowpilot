//! Interactive Telegram bot for flowpilot commands.
//!
//! Handles /lp commands via Telegram for remote management.

use std::sync::Arc;

use teloxide::prelude::*;
use tracing::{error, info};

use flowpilot_core::config::AppConfig;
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

    let positions = match orca_client.get_positions_for_wallet(&wallet_addr).await {
        Ok(p) => p,
        Err(e) => return format!("Error fetching positions: {}", e),
    };

    if positions.is_empty() {
        return "No active LP positions found.".to_string();
    }

    let mut position_data = Vec::new();
    for position in &positions {
        let pool = match orca_client.get_pool_state(&position.pool_address).await {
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
    let position = match orca_client.get_position(position_id).await {
        Ok(p) => p,
        Err(_) => return format_position_not_found(position_id),
    };

    let pool = match orca_client.get_pool_state(&position.pool_address).await {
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

    let positions = match orca_client.get_positions_for_wallet(&wallet_addr).await {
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
        if let Ok(pool) = orca_client.get_pool_state(addr).await {
            pools.push(pool);
        }
    }

    format_lp_pools(&pools)
}
