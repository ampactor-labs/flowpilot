# Edge Strategy Operations Guide

## Quick Start

```bash
# Run the edge strategy (live mode)
cargo run -p flowpilot -- run -c config/edge.toml --strategy edge

# Reset positions + PnL (after manual cleanup or fresh start)
cargo run -p flowpilot -- reset -c config/edge.toml --strategy edge
```

**Config location:** `config/edge.toml`
**Positions file:** `data/edge/edge_positions.json`

## Telegram Commands

When `[telegram]` is configured in `edge.toml`, the edge strategy spawns a command listener alongside the trading loop. All commands are prefixed with `/edge`:

| Command | Action |
|---------|--------|
| `/edge` or `/edge status` | Show positions, PnL, budget, win rate |
| `/edge close <symbol>` | Force-close position by token symbol |
| `/edge close all` | Force-close all open positions |
| `/edge pause` | Stop new entries (exits still active) |
| `/edge resume` | Resume full operation after pause |
| `/edge config` | Show key config values |
| `/edge gas` | Show SOL balance + trade runway |
| `/edge reset` | Reset positions + PnL |
| `/edge help` | Show command reference |

**Notes:**
- Commands only work from the configured `chat_id` in `[telegram]`
- Status/config/gas queries have a 5-second timeout
- `close` cancels trigger orders then market-sells via Jupiter Ultra
- `pause` keeps all exit logic running (trailing stops, stagnation, hard stop)
- `reset` clears in-memory state and saves empty positions file

## Copy Trading Setup

Copy trading watches smart-money wallets for token buys and generates candidates that flow through the normal scoring + safety pipeline. No special privilege — copy signals compete on merit.

### Finding Wallets

- **[KOLScan.io](https://kolscan.io/)** — Free Solana wallet tracker with PnL/win rate leaderboard. Best starting point.
- **[GMGN.ai](https://gmgn.ai/)** — Categorizes wallets as KOL/whale/smart money
- **[Axiom Trade](https://axiom.trade/)** — Y Combinator-backed, PnL/win rate leaderboards
- **Dune dashboards** — Search "Solana Alpha Wallet Signals"

### Selection Criteria

- ROI > 100% (30-day)
- Win rate > 60%
- Not too many trades per day (gambling signal)
- Recent activity (last 7 days)
- Start with 2-3 wallets, evaluate over 24-48h

### Configuration

```toml
copy_trade_enabled = true
copy_wallets = ["WALLET_ADDRESS_1", "WALLET_ADDRESS_2"]
copy_fixed_amount_usd = "5.00"
helius_api_key = "${HELIUS_API_KEY}"   # required for copy trading
```

**How it works:** Each scan cycle (60s), polls Helius REST API for recent swaps. Token buys become EdgeCandidate with `source: CopyTrade`. Uses 1 HTTP call per wallet per cycle — works on free Helius tier.

**Limitation:** Copy exit detection not yet implemented. Positions use normal TP/stop/stagnation exits, not "copied wallet sold" triggers.

## Config Tuning

### Entry Thresholds

| Parameter | Default | Description |
|-----------|---------|-------------|
| `min_signal_score` | 0.3 | Minimum composite score to enter |
| `min_liquidity_usd` | 10000 | Minimum pool liquidity |
| `min_volume_24h` | 5000 | Minimum 24h volume |
| `min_price_change_1h` | 2.0 | Minimum 1h price change % |
| `max_risk_score` | 30 | Maximum risk score (RugCheck danger threshold) |
| `min_token_age_hours` | 1.0 | Reject tokens younger than this |

### Exit Rules

| Parameter | Default | Description |
|-----------|---------|-------------|
| `take_profit_tier1_pct` | 30 | TP1: sell 33% at this % gain |
| `take_profit_tier2_pct` | 80 | TP2: sell 50% of remainder |
| `take_profit_tier3_pct` | 200 | TP3: sell all remaining |
| `trailing_stop_pct` | 10 | Trailing stop % from peak |
| `hard_stop_loss_pct` | 20 | Force-sell at this % loss |
| `stagnation_exit_after_mins` | 120 | Exit if stagnant after N minutes |
| `stagnation_exit_threshold_pct` | 5 | Minimum gain to avoid stagnation exit |
| `max_position_age_hours` | 24 | Force-close after N hours |

### Sizing

| Parameter | Default | Description |
|-----------|---------|-------------|
| `seed_budget_usd` | 20 | Starting budget |
| `target_position_usd` | 10 | Target per position (dynamic sizing) |
| `min_position_usd` | 5 | Minimum (Jupiter Trigger API floor) |
| `max_position_usd` | 500 | Maximum per position |
| `deploy_reserve_pct` | 25 | Keep this % liquid |
| `compound_loss_pct` | 50 | Losses reduce budget by this % |
| `loss_cooldown_secs` | 120 | Raise entry bar for N seconds after loss |

## Monitoring

### Expected Behavior Per Scan Cycle (60s)

1. Fast tick every 15s: check trigger fills, update trailing stops, check stagnation/age/hard stop
2. Slow tick every 60s: scan DexScreener + Jupiter, score candidates, safety check, enter positions
3. Telegram summary every 5 min (20 ticks)

### Log Patterns to Watch

- `scanning for entries` — slow tick running, shows candidate count + budget
- `safety gate rejected` — candidate failed one of the 4 safety layers (normal, most tokens fail)
- `loss cooldown active: raising entry bar` — recently lost, temporarily stricter
- `circuit breaker active` — portfolio drawdown hit threshold, entries halted
- `gas top-up succeeded` — auto USDC->SOL swap for gas

### Common Error Patterns

- `jupiter shield request failed` — Jupiter API down, tokens treated as unsafe (conservative)
- `rugcheck request failed` — RugCheck API unreachable (tokens rejected, fail-closed)
- `exit placement retry limit exceeded` — trigger order API failing repeatedly, force-selling
- `force-sell also failed, position stuck` — both trigger and market sell failed

## Troubleshooting

**No entries happening:**
- Check `scanning for entries` log — are there candidates?
- Check signal scores — may be below `min_signal_score`
- Check safety gate — RugCheck may be rejecting everything (check for API errors in logs)
- Check gas balance — may be paused due to low SOL
- Check circuit breaker — portfolio drawdown may have triggered

**Position stuck:**
- Use `/edge close <symbol>` to force-close
- If that fails, cancel trigger orders manually via Jupiter UI, then `/edge reset`

**Gas low:**
- Send SOL to your wallet address
- Or let `gas_topup_enabled = true` handle it (auto USDC->SOL swap)
- Check with `/edge gas`

**RugCheck always failing:**
- RugCheck is a free API — no API key needed
- If consistently failing, the RugCheck service may be down
- Tokens are rejected when RugCheck is unavailable (fail-closed behavior)
- Check service status: `curl -s "https://api.rugcheck.xyz/v1/tokens/JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN/report/summary" | jq .`

**Trigger order failed:**
- Jupiter Trigger API may be rate-limiting or down
- Strategy auto-retries up to 10 times
- After 10 failures, force-sells the position

## Wallet Management

```bash
# Check balances
solana balance <WALLET_ADDRESS>
spl-token accounts --owner <WALLET_ADDRESS>

# Gas runway = SOL_balance / est_sol_per_trade
# Default: 0.005 SOL per trade
# At 0.05 SOL: ~10 trades of runway
```

When to add more SOL:
- `/edge gas` shows < 5 trades of runway
- `gas_topup_enabled = true` will auto-swap USDC->SOL when below threshold
- Keep at least 0.03 SOL minimum for comfortable operation
