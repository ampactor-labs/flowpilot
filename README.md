# flowpilot

> **Status: retired (2026).** The strategy stopped clearing fees, so I shut it
> down — on data, which is the point. The engineering holds up: an 18-crate
> workspace with paper/live modes, a dedicated risk-gate crate, Jito bundle
> submission with landed-slot tracking (`crates/flowpilot-solana/src/jito.rs`),
> and backtest simulation of bundle behavior. The execution core lives on,
> rebuilt clean and tested against a real validator in CI, in
> [landed](https://github.com/ampactor-labs/landed).

Automated Solana token trading. Discovers trending tokens, filters for safety, and executes swaps via Jupiter.

The primary strategy is **edge** — multi-source signal scoring, 4-layer safety gate (Jupiter Shield + Token API audit + RugCheck + bundler detection), graduated take-profit exits via Jupiter Trigger API, and dynamic trailing stop-loss. Designed for micro-capital portfolios ($20+).

Other strategies (grid, arb, LP, DCA, alpha) exist in the codebase but edge is the active focus.

## Quick Start

```bash
# 1. Build
cargo build --release

# 2. Configure
cp .env.example .env
# Edit .env: set SOLANA_KEYPAIR_PATH, TELEGRAM_BOT_TOKEN, JUP_API_KEY

# 3. Paper trade (default — no real money)
cargo run -p flowpilot -- run -c config/edge.toml --strategy edge

# 4. Go live (after paper validation)
# Edit config/edge.toml: paper_mode = false, mode = "live"
cargo run -p flowpilot -- run -c config/edge.toml --strategy edge
```

## How Edge Works

```
Scanner + CopyTrader → Scorer → 4-Layer Safety Gate → Jupiter Ultra → Trigger Orders
  discover tokens       rank     Shield+Audit+RugCheck+Bundler  buy token    TP1/TP2/TP3 + trailing stop
```

Every `fast_tick_secs` (15s), edge runs a 5-step tick cycle:

1. **Check trigger fills** — query Jupiter Trigger API for filled TP/stop orders, record partial exits
2. **Update trailing stops** — for positions at new highs, cancel old stop and place a higher floor on-chain
3. **Age check** — force-close positions exceeding `max_position_age_hours` (sell remaining tokens, cancel triggers)
4. **Circuit breaker** — if portfolio drawdown >= `circuit_breaker_pct`, skip step 5
5. **Scan and enter** (every `scan_interval_secs`) — discover candidates, score them, safety-check, buy, place graduated exits + trailing stop on-chain

### Signal Scoring

`score_candidate` computes a 0.0–1.0 composite score:

| Factor | Weight | Description |
|---|---|---|
| Source quality | 15% | CopyTrade 1.0, OrganicScore 0.9, Trending 0.8, Boosted 0.7, TopTraded 0.6, Recent 0.5 |
| Momentum | 20% | Sweet spot: 5–15% 1h gain. Multi-timeframe bonus if 5m and 1h both positive |
| Organic score | 20% | Jupiter organic score 0–100 (filters wash trading) |
| Buy pressure | 10% | Buy/sell ratio for 1h; >0.7 = strong accumulation |
| Volume/liquidity | 10% | Turnover relative to pool size |
| Liquidity depth | 10% | Raw pool liquidity |
| Holder count | 5% | Token distribution |
| Audit cleanliness | 10% | Mint + freeze authorities renounced |

Anti-chase: score ×0.2 if 1h > +200%, ×0.1 if 24h > +500%.

### 4-Layer Safety Gate

Every candidate passes four layers before entry:

1. **Shield** — basic sanity: mint/freeze authority status, token age, liquidity existence
2. **Audit** — configurable field checks (organic score thresholds, authority requirements)
3. **RugCheck** — free on-chain risk analysis: authority status, LP lock, holder concentration. Fail-closed: API errors block the token
4. **Bundler detection** — Solana Tracker bundler concentration check. Fail-open: API errors skip this check

### Graduated Take-Profit

After entry, three on-chain sell orders are placed immediately via Jupiter Trigger API:

| Tier | Target | Amount |
|---|---|---|
| TP1 | entry + 30% | 33% of position |
| TP2 | entry + 80% | 50% of remaining |
| TP3 | entry + 200% | All remaining |
| Stop | trailing (10% from peak) | All remaining |

Exits execute via Jupiter's keeper network — no local polling required. Positions survive process restarts.

### Hard Stop-Loss

If a position drops 20% from entry price (`hard_stop_loss_pct`), edge force-sells via market swap with emergency slippage (5%). This is checked every fast tick (15s), independent of trigger orders.

### Tiered Slippage

Different swap types use different slippage tolerances:

| Swap type | Tier | Default |
|---|---|---|
| Entry buy | `slippage_entry_bps` | 100 (1%) |
| Sell-back, gas topup | `slippage_exit_bps` | 200 (2%) |
| Hard stop, age expired, force-sell | `slippage_emergency_bps` | 500 (5%) |

### Dynamic Gas Topup

SOL gas balance is checked every tick. When balance drops below `est_sol_per_trade * gas_topup_runway_trades` (default: 0.005 × 5 = 0.025 SOL), edge automatically swaps USDC → SOL:

- **Target**: 4× runway (enough for ~20 trades)
- **Amount**: computed dynamically from current SOL price
- **Sanity clamp**: $1–$20 per topup
- **Absolute floor**: `min_sol_reserve` (0.01 SOL) — halt everything if below

## Configuration

Edge uses a dedicated config file: `config/edge.toml`.

```toml
mode = "paper"              # "paper" or "live"
log_level = "info"
db_path = "data/flowpilot.db"

[telegram]
bot_token = "${TELEGRAM_BOT_TOKEN}"
chat_id = 8200155776
alert_on_trade = true
alert_on_error = true
daily_report_hour_utc = 0

[risk]
max_drawdown_pct = "25.0"
max_position_pct = "50.0"
daily_loss_limit_usd = "20.0"

[solana]
rpc_url = "https://api.mainnet-beta.solana.com"
ws_url = "wss://api.mainnet-beta.solana.com"
keypair_path = "${SOLANA_KEYPAIR_PATH}"

[edge]
enabled = true
paper_mode = true

# ── Scanning ──
scan_interval_secs = 60             # Full scan cycle
fast_tick_secs = 15                 # Price updates, trailing stops, trigger fills
telegram_summary_interval_ticks = 20  # Portfolio summary every 5 min (20 × 15s)
min_signal_score = 0.3              # Minimum composite score (0.0–1.0)
min_liquidity_usd = 10000.0
min_volume_24h = 5000.0
min_price_change_1h = 2.0
max_risk_score = 30                 # RugCheck danger threshold

# ── Dynamic Sizing ──
seed_budget_usd = "20.00"
compound_profits = true
target_position_usd = "10.00"
min_position_usd = "5.00"
max_position_usd = "500.00"
max_position_liquidity_pct = 2.0
min_positions = 2
max_positions_cap = 20
min_exit_order_usd = "5.00"         # Jupiter Trigger API minimum

# ── Take-Profit ──
take_profit_tier1_pct = "30.0"      # TP1: sell 33% at +30%
take_profit_tier2_pct = "80.0"      # TP2: sell 50% of remaining at +80%
take_profit_tier3_pct = "200.0"     # TP3: sell all at +200%
trailing_stop_pct = "10.0"          # Trailing stop width from peak

# ── Risk ──
circuit_breaker_pct = "25.0"        # Halt entries at 25% portfolio drawdown
slippage_entry_bps = 100            # 1% — entries
slippage_exit_bps = 200             # 2% — trailing stop, sell-back, gas topup
slippage_emergency_bps = 500        # 5% — hard stop, age expired, force-sell
max_position_age_hours = 24
hard_stop_loss_pct = "20.0"         # Force-sell if down 20% from entry
daily_summary_hour_utc = 255        # Disabled (orchestrator daily report covers this)

# ── Safety / Gas ──
min_token_age_hours = 1.0
min_sol_reserve = 0.01              # Absolute floor — halt if below
gas_topup_enabled = true
est_sol_per_trade = 0.005           # ~0.002–0.005 SOL per Jupiter Ultra swap
gas_topup_runway_trades = 5         # Topup when < 5 trades of gas left
# ── Copy Trading (opt-in) ──
copy_trade_enabled = false
copy_wallets = []
copy_fixed_amount_usd = "5.00"
# helius_api_key = "${HELIUS_API_KEY}"  # Required for copy trading

# ── APIs ──
jupiter_api_key = "${JUP_API_KEY}"
data_dir = "data/edge"
```

### Environment Variables

```bash
# Required
SOLANA_KEYPAIR_PATH=/path/to/keypair.json

# Required for edge
JUP_API_KEY=...                     # Higher rate limits on Jupiter APIs

# Notifications
TELEGRAM_BOT_TOKEN=...
```

## CLI Commands

```bash
# Run edge strategy (primary use case)
flowpilot run -c config/edge.toml --strategy edge

# Run in paper mode (overrides config)
flowpilot run -c config/edge.toml --strategy edge --paper

# Reset edge positions (clear state, start fresh)
flowpilot reset -c config/edge.toml --strategy edge

# Status and analytics
flowpilot status                    # P&L summary from database
flowpilot metrics --strategy edge   # Performance metrics
flowpilot export -f csv -o trades.csv  # Export trade history

# Other strategies
flowpilot run --strategy grid       # Grid trading (Crypto.com)
flowpilot run --strategy arb        # Solana DEX arbitrage
flowpilot run --strategy dca        # Dollar-cost averaging
flowpilot run --strategy alpha      # Simpler momentum strategy
flowpilot run --strategy all        # All enabled strategies

# LP management
flowpilot lp status                 # LP portfolio overview
flowpilot lp open SOL/USDC --lower 100 --upper 150 --amount 10
flowpilot lp close <id>
flowpilot lp collect <id|all>
flowpilot lp rebalance <id>

# Backtesting
flowpilot backtest -c config.toml -p prices.csv

# Tax reporting
flowpilot tax-report --year 2024 --method fifo -o report.csv

# Web server (REST API + WebSocket)
flowpilot server --host 127.0.0.1 --port 8080

# Telegram bot mode
flowpilot bot
```

### Reset Command

`flowpilot reset` clears strategy state so you can start fresh. Currently implemented for edge:

```bash
flowpilot reset -c config/edge.toml --strategy edge
```

This deletes `data/edge/edge_positions.json` (the position state file). Use cases:

- **Before going live** — clear paper trade positions so live starts clean
- **After a bad run** — wipe stale positions that may have incorrect state
- **Config changes** — when changing position sizing, TP tiers, or budget, reset avoids conflicts with existing positions
- **Debugging** — start from a known-clean state to isolate issues

Note: reset does NOT cancel on-chain Jupiter Trigger orders. If you have live trigger orders, they will continue executing. Check your wallet on Solscan before resetting in live mode.

## Going Live Checklist

1. Paper trade for 2+ hours — verify entries, exits, trailing stops, Telegram alerts
2. Wallet has >= `seed_budget_usd` in USDC ($20 default + gas topup headroom)
3. Wallet has >= 0.02 SOL (above the 0.01 absolute floor)
4. `JUP_API_KEY` is set and valid
6. Reset edge state: `flowpilot reset -c config/edge.toml --strategy edge`
7. Edit `config/edge.toml`: set `paper_mode = false` and `mode = "live"`
8. Run: `cargo run -p flowpilot -- run -c config/edge.toml --strategy edge`
9. Monitor Telegram alerts and logs (`log_level = "debug"` initially)

## Architecture

```
bins/flowpilot/          CLI + orchestrator binary
crates/
  flowpilot-core/        Types, traits, config, errors (Decimal everywhere)
  flowpilot-edge/        Edge strategy (scoring, safety, positions, paper executor)
  flowpilot-solana/      Solana RPC client, wallet signing
  flowpilot-risk/        Risk gate, circuit breaker, position limits
  flowpilot-pnl/         P&L tracking, SQLite persistence
  flowpilot-notify/      Telegram alerts
  flowpilot-grid/        Grid trading strategy (Crypto.com)
  flowpilot-arb/         DEX arbitrage (Jupiter/Raydium/Orca + Jito)
  flowpilot-lp/          Orca Whirlpool LP management
  flowpilot-dca/         Dollar-cost averaging
  flowpilot-alpha/       Simpler momentum strategy (predecessor to edge)
  flowpilot-paper/       Paper trading execution layer
  flowpilot-analytics/   Tax lots, performance metrics, Sharpe ratio
  flowpilot-api/         REST API handlers
  flowpilot-web/         Web server (REST + WebSocket)
  flowpilot-backtest/    Strategy backtesting framework
```

All financial math uses `rust_decimal::Decimal` — never floating point for money. Signal metrics (`price_usd`, `volume_24h`) from external APIs use `f64`.

## Risks

- **Rug risk**: 4-layer safety gate reduces but does not eliminate scam exposure. Never risk more than you can lose.
- **Slippage**: low-liquidity tokens have wide spreads. Tiered slippage helps but can't eliminate it.
- **Jupiter Trigger API**: exits depend on Jupiter's keeper network. Keepers may be slow or temporarily unavailable.
- **On-chain fees**: each entry places 4 trigger orders (TP1, TP2, TP3, stop). Each costs SOL gas.
- **Copy trading latency**: you lag behind the copied wallet. Best-effort signal, not guaranteed same-price fill.
- **Network issues**: executor retries on transient errors; trigger API retries 3× with backoff. Temporary outages handled gracefully.
- **Crash recovery**: positions persist to disk every tick. Trigger orders live on-chain (survive restarts).

## Security

- Never commit `.env` or keypair files — they're in `.gitignore`
- Use a **dedicated bot wallet** with only trading funds
- Set tight risk limits in `[risk]` — the circuit breaker is your safety net
- `JUP_API_KEY` should only be in `.env`, never in config files

## Troubleshooting

**"no candidates found" every cycle** — normal when the market is quiet. Candidates must pass all filters. Lower `min_price_change_1h` or `min_signal_score` to widen the funnel.

**"rugcheck request failed"** — RugCheck is a free API with no key required. If it's returning errors, the service may be temporarily down. Tokens are rejected (fail-closed) when RugCheck is unavailable.

**"Jupiter Ultra swap failed"** — check USDC + SOL balance. May be insufficient liquidity or temporary API issues.

**Gas runs out** — if `gas_topup_enabled = true`, this should self-heal. Check that USDC balance is sufficient for topup. If wallet has < 0.01 SOL, edge halts all activity.

**Positions stuck after restart** — trigger orders live on-chain and will execute independently. Check position state in `data/edge/edge_positions.json`. Use `flowpilot reset` to clear if needed.

**Build fails on Solana crates** — needs 2 GB+ RAM. Consider building locally and copying the binary.

## License

MIT
