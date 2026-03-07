# Flowpilot Architecture Guide

Deep walkthrough of the codebase for maintaining and extending the project independently. All file references are relative to the project root.

---

## 1. Workspace Overview

Flowpilot is a 17-crate Rust workspace (Edition 2024, resolver 3) plus one binary crate. The workspace is organized in dependency layers -- inner layers have no knowledge of outer layers.

```
Layer 0: flowpilot-core           Pure types, traits, config, error
Layer 1: risk, pnl, notify,       Infrastructure (depend only on core)
         exchange, analytics
Layer 2: flowpilot-solana          Solana RPC, Jito, wallet
Layer 3: grid, arb, lp, dca,      Strategies and adapters
         paper, alpha, edge
Layer 4: backtest, api             Aggregation
Layer 5: flowpilot-web             Presentation (Axum)
Layer 6: bins/flowpilot            Binary orchestrator
```

---

## 2. Core Abstractions (flowpilot-core)

All cross-crate contracts live in `crates/flowpilot-core/src/traits.rs`. This is the most important file in the codebase.

### 2.1 Exchange Trait

**File:** `crates/flowpilot-core/src/traits.rs:17-40`

```rust
pub trait Exchange: Send + Sync {
    async fn balance(&self, asset: &str) -> Result<Decimal, FlowpilotError>;
    async fn ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError>;
    async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError>;
    async fn cancel_order(&self, pair: &TradePair, order_id: &str) -> Result<(), FlowpilotError>;
    async fn open_orders(&self, pair: &TradePair) -> Result<Vec<Order>, FlowpilotError>;
    async fn subscribe_price(&self, pair: &TradePair) -> Result<PriceStream, FlowpilotError>;
    async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError>;
}
```

**Implementors:**
- `CexClient` in `crates/flowpilot-exchange/` -- Crypto.com CEX REST + WebSocket
- `PaperExchange` in `crates/flowpilot-paper/` -- simulated exchange using real price feeds

The alpha and edge strategies do NOT use the `Exchange` trait -- they have their own `SwapExecutor` trait that wraps Jupiter Ultra directly.

### 2.2 Strategy Trait

**File:** `crates/flowpilot-core/src/traits.rs:46-68`

```rust
pub trait Strategy: Send + Sync {
    fn name(&self) -> &str;
    fn risk_profile(&self) -> RiskProfile;
    async fn initialize(&mut self) -> Result<(), FlowpilotError>;
    async fn run(&mut self, shutdown: watch::Receiver<bool>) -> Result<(), FlowpilotError>;
    async fn teardown(&mut self) -> Result<(), FlowpilotError>;
    fn current_state(&self) -> StrategyState;
}
```

**Lifecycle:**
1. `initialize()` -- load state from disk, validate config, check balances
2. `run(shutdown)` -- main loop, runs until shutdown signal
3. `teardown()` -- save state, cancel orders, clean up

**Implementors:**
- `GridStrategy` (`crates/flowpilot-grid/src/grid.rs`)
- `ArbStrategy` (`crates/flowpilot-arb/`)
- `LpStrategy` (`bins/flowpilot/src/lp_strategy.rs`)
- `DcaStrategy` (`crates/flowpilot-dca/`)
- `AlphaStrategy` (`crates/flowpilot-alpha/src/strategy.rs`)
- `EdgeStrategy` (`crates/flowpilot-edge/src/strategy.rs`)

### 2.3 RiskGate Trait

**File:** `crates/flowpilot-core/src/traits.rs:73-89`

```rust
pub trait RiskGate: Send + Sync {
    async fn check_order(&self, order: &NewOrder, portfolio: &Portfolio) -> RiskDecision;
    async fn check_drawdown(&self, portfolio: &Portfolio) -> RiskDecision;
    fn record_trade(&mut self, trade: &Trade);
    fn is_circuit_breaker_active(&self) -> bool;
    fn reset_daily(&mut self);
}
```

**The 5-step gate** (in `crates/flowpilot-risk/src/lib.rs:103-144`):

1. **Circuit breaker** -- checks portfolio drawdown against `max_drawdown_pct`
2. **Daily loss limit** -- rejects if cumulative daily realized loss exceeds `daily_loss_limit_usd`
3. **Open orders limit** -- rejects if portfolio has too many open orders
4. **Position size limit** -- rejects or reduces if order exceeds `max_position_pct` of portfolio
5. **Stop losses** -- rejects if any per-strategy stop-loss is triggered

The `RiskManager` is shared across strategies via `Arc<RwLock<dyn RiskGate>>`.

### 2.4 Notifier Trait

**File:** `crates/flowpilot-core/src/traits.rs:94-104`

```rust
pub trait Notifier: Send + Sync {
    async fn send_alert(&self, alert: Alert) -> Result<(), FlowpilotError>;
    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError>;
    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError>;
}
```

**Implementor:** `TelegramNotifier` in `crates/flowpilot-notify/src/telegram.rs`

### 2.5 StrategyModifier Trait

**File:** `crates/flowpilot-core/src/traits.rs:230-248`

```rust
pub trait StrategyModifier: Send + Sync {
    fn name(&self) -> &str;
    fn before_tick(&mut self, state: &ModifierState) -> ModifierAction;
    fn after_tick(&mut self, state: &ModifierState) -> ModifierAction;
    fn reset(&mut self) {}
}
```

Used with `ComposedStrategy` (in `crates/flowpilot-core/src/modifiers.rs`) to wrap strategies with cross-cutting behavior. Built-in modifiers:
- `TrailingStopModifier` -- pauses strategy if price drawdown exceeds threshold
- `TimePauseModifier` -- pauses during specified hours (e.g., low-liquidity overnight)
- `AutoRebalanceModifier` -- triggers rebalance when price deviation exceeds threshold

### 2.6 Key Data Types

**File:** `crates/flowpilot-core/src/types.rs`

| Type | Purpose |
|---|---|
| `TradePair` (line 15) | Base/quote pair (e.g., BTC/USDT) |
| `NewOrder` (line 84) | Order request -- all money fields are `Decimal` |
| `Order` (line 100+) | Exchange order with status |
| `Trade` (line 150+) | Executed fill |
| `Portfolio` (line 294+) | Snapshot for risk checks: total_value, drawdown, open_orders |
| `RiskDecision` (line 258) | Enum: `Approved`, `Rejected { reason }`, `ReduceSize { max_quantity }` |
| `StrategyState` | Enum: `Initializing`, `Running`, `Paused`, `Stopped`, `Error` |

### 2.7 Error Type

**File:** `crates/flowpilot-core/src/error.rs`

`FlowpilotError` is a `thiserror`-derived enum with variants for each subsystem: `Exchange`, `OrderRejected`, `InsufficientBalance`, `RateLimited`, `RiskViolation`, `CircuitBreaker`, `SolanaRpc`, `TransactionFailed`, `Strategy`, `Config`, `Database`, etc.

Library crates return `FlowpilotError`. The binary crate wraps with `anyhow`.

---

## 3. Strategy Deep Dives

### 3.1 Alpha Strategy -- 8-Step Tick Cycle

**File:** `crates/flowpilot-alpha/src/strategy.rs:94-380`

The alpha strategy is a signal-driven momentum trader. Every `scan_interval_secs` (default 300s), it runs one `tick()`:

```
Step 1: SCAN         scanner.scan()                    Fetch trending tokens from Jupiter + DexScreener
Step 2: FILTER       filter by open_mints              Skip tokens already held
Step 3: BUDGET       check available_budget()          Ensure budget and slot availability
Step 4: SAFETY       safety.check(&mint)               4-layer safety gate (Shield + Audit + RugCheck + Bundler)
Step 5: ENTER        executor.execute_swap()            Buy via Jupiter Ultra (USDC -> token)
Step 6: MONITOR      executor.price(&mint)             Update current prices for open positions
Step 7: EXIT         positions.check_exits()            Close positions hitting trailing stop / take-profit / age limit
Step 8: SAVE         positions.save()                   Persist state to data/alpha_positions.json
```

**Key components:**

| Component | Trait | Implementation | File |
|---|---|---|---|
| Scanner | `TokenScanner` | `AlphaScanner` | `crates/flowpilot-alpha/src/scanner.rs` |
| Safety | `SafetyGate` | `TokensafeClient` | `crates/flowpilot-alpha/src/safety.rs` |
| Executor | `SwapExecutor` | `JupiterUltraExecutor` | `crates/flowpilot-alpha/src/executor.rs` |
| Positions | (concrete) | `PositionManager` | `crates/flowpilot-alpha/src/positions.rs` |

**Exit conditions** (checked in step 7):
- Take-profit: `pnl_pct >= take_profit_pct` (default 100% = 2x)
- Trailing stop: price fell `trailing_stop_pct` from `highest_price` (default 15%)
- Age limit: position open > `max_position_age_hours` (default 48h)

**Data flow for entry:**
1. Scanner returns `Vec<TokenCandidate>` with price/volume/liquidity/organic metrics
2. Filter removes tokens already in portfolio
3. Budget gate checks `available_budget >= position_size_usd` AND `open_count < max_positions`
4. Safety gate queries RugCheck for danger-level risks, bundler detection via Solana Tracker
5. Risk gate (`RiskManager.check_order()`) validates portfolio-level limits
6. Executor sends Jupiter Ultra swap order (USDC -> token)
7. Raw lamport output is normalized to human units: `token_amount = raw_amount / 10^decimals`
8. Position is recorded with entry price = `position_size_usd / token_amount`

### 3.2 Edge Strategy -- 6-Step Tick Cycle

**File:** `crates/flowpilot-edge/src/strategy.rs:92-229`

The edge strategy adds multi-source scoring, 4-layer safety gate, and on-chain exit orders (Jupiter Trigger API) for autonomous exits.

```
Step 1: CHECK TRIGGER FILLS    check_trigger_fills()           Detect filled on-chain orders by absence
Step 1b: RETRY EXITS           positions_needing_exits()       Retry failed exit order placement (up to 10x)
Step 2: TRAILING STOPS         update_prices_and_trailing_stops()  Update prices, raise trailing stops on new highs
Step 2b: PAPER FILLS           check_simulated_fills()         Paper mode: simulate trigger order execution
Step 3: AGE CHECK              check_age_expired()             Force-sell positions past max_position_age_hours
Step 4: CIRCUIT BREAKER        check_circuit_breaker()         Halt entries if drawdown >= circuit_breaker_pct
Step 5: SCAN & ENTER           scan_and_enter()                Multi-source scan, score, safety, buy, place triggers
Step 6: PERSIST                positions.save()                Save to data/edge/edge_positions.json
```

**Key difference from alpha:** Exits are on-chain. After buying a token, edge immediately places graduated exit orders:

| Tier | Trigger | Action |
|---|---|---|
| TP1 | Entry price + 50% | Sell 33% of tokens |
| TP2 | Entry price + 100% | Sell 50% of remaining tokens |
| TP3 | Entry price + 200% | Sell all remaining tokens |
| Trailing Stop | Current floor (15% below highest) | Sell all remaining tokens |

These are Jupiter Trigger API limit orders executed by on-chain keepers -- they fire even if the bot is offline.

**Key components:**

| Component | Trait | Live Implementation | Paper Implementation | File |
|---|---|---|---|---|
| Scanner | `TokenScanner` | `EdgeScanner` | same | `scanner.rs` |
| Safety | `SafetyGate` | `EdgeSafetyGate` | same | `safety.rs` |
| Executor | `SwapExecutor` | `EdgeExecutor` | `PaperExecutor` | `executor.rs`, `paper.rs` |
| Triggers | `TriggerManager` | `EdgeTriggerManager` | `PaperTriggerManager` | `trigger.rs`, `paper.rs` |
| Copy Trading | (concrete) | `CopyTrader` | same | `copy_trader.rs` |
| Scoring | (function) | `score_candidate()` | same | `scoring.rs` |
| Positions | (concrete) | `EdgePositionManager` | same | `positions.rs` |

### 3.3 Edge Scoring System

**File:** `crates/flowpilot-edge/src/scoring.rs:12-44`

Eight weighted factors produce a composite score (0.0-1.0):

| Factor | Weight | Scoring Logic |
|---|---|---|
| Source quality | 0.15 | CopyTrade=1.0, JupiterOrganic=0.9, Trending=0.8, DexScreener=0.7, TopTraded=0.6, Recent=0.5 |
| Momentum | 0.20 | Sweet spot 5-15% 1h change = 1.0; bonus for multi-timeframe alignment |
| Organic score | 0.20 | `organic_score / 100`; fallback 0.5 if unknown |
| Buy pressure | 0.10 | buy_volume / (buy+sell) for 1h; >0.7=1.0, <0.3=0.1 |
| Vol/Liq ratio | 0.10 | Sweet spot 3-3.5x = 1.0 |
| Liquidity depth | 0.10 | $10k=0.3, $50k=0.7, $500k+=1.0 |
| Holder count | 0.05 | <100=0.2, 500+=0.8, 5000+=1.0 |
| Audit cleanliness | 0.10 | Both authorities disabled=1.0, both active=0.3 |

**Anti-chase multipliers** (applied post-scoring):
- 1h change > 100%: score *= 0.2
- 24h change > 500%: score *= 0.1
- JupiterRecent + no organic score: score *= 0.5

### 3.4 Edge 4-Layer Safety Gate

**File:** `crates/flowpilot-edge/src/safety.rs:210-256`

All four layers must pass (`shield_ok && audit_ok && rugcheck_ok && bundler_ok`):

1. **Jupiter Shield** (line 85-114): Queries `api.jup.ag/ultra/v1/shield?mints=<mint>`. Returns warnings list. Pass = empty warnings.

2. **Token API Audit** (line 118-137): Checks `audit_mint_disabled` and `audit_freeze_disabled` fields from the `EdgeCandidate`. Both must be `true`. Exception: organic_score > 80 overrides.

3. **RugCheck** (line 141-209): Free on-chain risk analysis via `api.rugcheck.xyz`. Checks for danger-level risks: authority status, LP lock, holder concentration. No API key required. Fail-closed: API errors block the token.

4. **Bundler detection**: Solana Tracker bundler concentration check. Detects tokens with high bundler activity (coordinated buys). Fail-open: API errors skip this check.

---

## 4. Orchestrator and Startup

**File:** `bins/flowpilot/src/orchestrator.rs`

The orchestrator is the top-level coordinator in the binary crate.

### 4.1 Startup Sequence

1. Parse CLI args (`bins/flowpilot/src/cli.rs`)
2. Load config via `AppConfig::load()` with env var interpolation
3. Initialize tracing/logging
4. Create `Notifier` (Telegram, if configured)
5. Create shared `RiskManager` wrapped in `Arc<RwLock<>>`
6. Create `Exchange` (Paper or Live CexClient)
7. Open SQLite trade store
8. Create strategies based on `--strategy` flag and config `enabled` fields
9. Call `initialize()` on each strategy
10. Set up SIGINT/SIGTERM handler with shutdown channel (`watch::channel`)
11. Spawn each strategy as a `tokio::spawn` task
12. Wait for all tasks to complete

### 4.2 Shutdown Sequence

1. Signal handler sends `true` on the shutdown channel
2. Each strategy's `run()` loop sees `shutdown.changed()` and exits
3. `teardown()` is called with a 30-second timeout per strategy
4. Orchestrator waits for all task handles
5. Final Telegram notification sent

### 4.3 Strategy Creation

The orchestrator creates strategies with dependency injection (see `orchestrator.rs:364-449`):

- **Alpha**: creates `AlphaScanner`, `TokensafeClient`, `JupiterUltraExecutor`, `PositionManager`, wires to `AlphaStrategy::new()`
- **Edge**: creates `EdgeScanner`, `EdgeSafetyGate`, paper or live `Executor`/`TriggerManager` based on `paper_mode`, wires to `EdgeStrategy::new()`

---

## 5. Crate-by-Crate Reference

### Layer 0: flowpilot-core

**Purpose:** Pure definitions. No business logic. Every other crate depends on this.

| Module | Key Types | What to Find Here |
|---|---|---|
| `traits.rs` | `Exchange`, `Strategy`, `RiskGate`, `Notifier`, `StrategyModifier` | All cross-crate interfaces |
| `types.rs` | `TradePair`, `NewOrder`, `Order`, `Trade`, `Portfolio`, `RiskDecision` | Shared data structures |
| `config.rs` | `AppConfig`, `GridConfig`, `AlphaConfig`, `EdgeConfig`, `RiskConfig` | TOML config structs |
| `error.rs` | `FlowpilotError` | Central error enum |
| `modifiers.rs` | `ComposedStrategy`, `TrailingStopModifier`, `TimePauseModifier` | Strategy composition framework |
| `decimal.rs` | Decimal utilities | Math helpers |

### Layer 1: Infrastructure

**flowpilot-risk** (`crates/flowpilot-risk/`):
- `lib.rs`: `RiskManager` implementing `RiskGate` -- the 5-step order gate
- `circuit_breaker.rs`: `CircuitBreaker` -- trips at `max_drawdown_pct`, cooldown timer
- `limits.rs`: `LimitChecker` -- daily loss, open orders, position size checks
- `position.rs`: `PositionTracker` -- tracks per-asset quantities and avg entry prices
- `stop_loss.rs`: `StopLoss` -- per-strategy stop-loss thresholds

**flowpilot-pnl** (`crates/flowpilot-pnl/`):
- `persistence.rs`: `TradeStore` -- SQLite CRUD for trade history
- `tracker.rs`: `PnlTracker` -- realized P&L, win/loss counters

**flowpilot-notify** (`crates/flowpilot-notify/`):
- `telegram.rs`: `TelegramNotifier` -- sends alerts via Telegram Bot API (teloxide)

**flowpilot-exchange** (`crates/flowpilot-exchange/`):
- Crypto.com Exchange REST + WebSocket client implementing `Exchange` trait

**flowpilot-analytics** (`crates/flowpilot-analytics/`):
- `TaxCalculator` -- FIFO/LIFO/HIFO cost basis tracking
- `TradeExporter` -- CSV/JSON export, Form 8949 generation
- Performance metrics (Sharpe, drawdown, win rate)

### Layer 2: Solana Platform

**flowpilot-solana** (`crates/flowpilot-solana/`):
- `jito.rs`: `JitoClient` -- bundle builder (max 5 tx) and submitter via Jito block engine
- `wallet.rs`: `Wallet` -- Solana keypair wrapper
- `swap.rs`: `SwapOrder`/`SwapResult` types, shared by alpha and edge
- Exports `USDC_MINT` and `WSOL_MINT` constants

### Layer 3: Strategies

**flowpilot-grid** (`crates/flowpilot-grid/`):
- `grid.rs`: `GridStrategy`, `calculate_grid_levels()` (arithmetic and geometric)
- `state.rs`: `GridState` -- persisted grid level tracking
- `backtest.rs`: Grid backtesting against historical price data

**flowpilot-arb** (`crates/flowpilot-arb/`):
- `ArbStrategy` -- Solana DEX arbitrage with Jupiter routing
- Uses Jito bundles for MEV-protected execution

**flowpilot-lp** (`crates/flowpilot-lp/`):
- `il.rs`: `calculate_impermanent_loss()` for concentrated LP
- `rebalance/strategies.rs`: Multiple rebalance strategies (Centered, FeeAware, VolatilityAdaptive)
- `rebalance/tick_math.rs`: `price_to_tick()`, `tick_to_price()` (Uniswap v3 math)
- `rebalance/executor.rs`: Jito-powered rebalance execution
- `billing.rs`: Performance fee model

**flowpilot-dca** (`crates/flowpilot-dca/`):
- `DcaStrategy` -- dollar-cost averaging with interval and price bounds

**flowpilot-paper** (`crates/flowpilot-paper/`):
- `PaperExchange` -- simulated exchange using real price feeds from a wrapped `Exchange`

**flowpilot-alpha** (`crates/flowpilot-alpha/`):
- See section 3.1 above for detailed walkthrough

**flowpilot-edge** (`crates/flowpilot-edge/`):
- See sections 3.2-3.4 above for detailed walkthrough

### Layer 4-5: API and Web

**flowpilot-api** (`crates/flowpilot-api/`):
- `FlowpilotCommandBus` -- unified handler for LP, grid, arb, risk, status operations
- Handler traits for each subsystem

**flowpilot-web** (`crates/flowpilot-web/`):
- Axum router with JWT authentication
- REST endpoints + WebSocket for real-time updates

### Layer 6: Binary

**bins/flowpilot:**
- `cli.rs`: Clap CLI definitions (commands, flags, strategy choice enum)
- `main.rs`: Command dispatch, logging init
- `orchestrator.rs`: Strategy initialization and lifecycle management
- `lp_commands.rs` / `lp_strategy.rs`: LP subcommand handlers

---

## 6. Extension Points

### 6.1 Adding a New Strategy

1. Create a new crate: `crates/flowpilot-mystrat/`
2. Add to `Cargo.toml` workspace members
3. Implement the `Strategy` trait:

```rust
use async_trait::async_trait;
use flowpilot_core::traits::Strategy;
use flowpilot_core::types::{RiskProfile, StrategyState};
use flowpilot_core::error::FlowpilotError;

pub struct MyStrategy { /* fields */ }

#[async_trait]
impl Strategy for MyStrategy {
    fn name(&self) -> &str { "my-strategy" }
    fn risk_profile(&self) -> RiskProfile { RiskProfile::Medium }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        // Load state, validate config
        Ok(())
    }

    async fn run(&mut self, mut shutdown: tokio::sync::watch::Receiver<bool>) -> Result<(), FlowpilotError> {
        loop {
            if *shutdown.borrow() { break; }
            self.tick().await?;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(60)) => {},
                _ = shutdown.changed() => { break; }
            }
        }
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        // Save state, cancel orders
        Ok(())
    }

    fn current_state(&self) -> StrategyState { StrategyState::Running }
}
```

4. Add a config struct to `crates/flowpilot-core/src/config.rs`
5. Add a variant to `StrategyChoice` in `bins/flowpilot/src/cli.rs`
6. Wire it up in `bins/flowpilot/src/orchestrator.rs` (follow the pattern of existing strategies)
7. Always call `risk_gate.read().await.check_order()` before placing orders

### 6.2 Adding a New Exchange

1. Implement the `Exchange` trait from `crates/flowpilot-core/src/traits.rs:17-40`
2. All price/quantity/fee values must be `rust_decimal::Decimal`
3. Add config struct (follow `CexConfig` pattern in `config.rs`)
4. Wire in orchestrator's `create_exchange()` method

### 6.3 Adding a New Safety Gate (Alpha)

Implement the `SafetyGate` trait from `crates/flowpilot-alpha/src/types.rs:156-159`:

```rust
#[async_trait]
pub trait SafetyGate: Send + Sync {
    async fn check(&self, mint: &str) -> anyhow::Result<SafetyResult>;
}
```

### 6.4 Adding a New Safety Gate (Edge)

Edge has a different signature with optional candidate data (`crates/flowpilot-edge/src/types.rs:252-261`):

```rust
#[async_trait]
pub trait SafetyGate: Send + Sync {
    async fn check(&self, mint: &str, candidate: Option<&EdgeCandidate>) -> anyhow::Result<SafetyResult>;
}
```

### 6.5 Adding a New Scan Source (Edge)

To add a new token discovery source:

1. Add a variant to `SignalSource` in `crates/flowpilot-edge/src/types.rs:57-75`
2. Add a scan method in `crates/flowpilot-edge/src/scanner.rs`
3. Add a source quality score in `crates/flowpilot-edge/src/scoring.rs:47-56`
4. Call the new scan method from `EdgeScanner::scan()` and merge results

### 6.6 Modifying Exit Tiers (Edge)

Exit tier percentages are in the config (`EdgeConfig`). To change the structure (e.g., add a 4th tier):

1. Add variant to `ExitTier` in `crates/flowpilot-edge/src/types.rs:143-153`
2. Modify `place_graduated_exits()` in trigger manager implementation (`crates/flowpilot-edge/src/trigger.rs`)
3. Add config fields to `EdgeConfig` in `crates/flowpilot-core/src/config.rs`

### 6.7 Adding Config Fields

1. Add field with serde attributes to the config struct in `crates/flowpilot-core/src/config.rs`
2. Add default value function if using `#[serde(default = "...")]`
3. Update `config/default.toml` with the new field (commented out with documentation)
4. Use the field in the strategy code

---

## 7. Common Modification Patterns

### 7.1 Changing Position Sizes

**Alpha:** Set `position_size_usd` in `[alpha]` config. Each position uses exactly this amount.

**Edge:** Position size is dynamically calculated via `EdgePositionManager::calculate_position_size()` in `crates/flowpilot-edge/src/positions.rs`. It divides remaining budget by remaining slots.

### 7.2 Changing Scan Sources

Both alpha and edge scanners query Jupiter Token API v2 endpoints:
- `/tokens/v2/trending` -- trending tokens
- `/tokens/v2/top-traded` -- highest volume
- `/tokens/v2/top-organic` -- highest organic activity
- `/tokens/v2/recently-added` -- new listings
- DexScreener boosted tokens endpoint

Scanner implementations:
- Alpha: `crates/flowpilot-alpha/src/scanner.rs`
- Edge: `crates/flowpilot-edge/src/scanner.rs`

To add/remove sources, modify the `scan()` method in these files.

### 7.3 Adjusting Scoring Weights

Edit the weights in `crates/flowpilot-edge/src/scoring.rs:24-30`:

```rust
let mut score = source * 0.15
    + momentum * 0.20
    + organic * 0.20
    + buy_pressure * 0.10
    + vol_liq * 0.10
    + depth * 0.10
    + holders * 0.05
    + audit * 0.10;
```

Weights must sum to 1.0.

---

## 8. Debugging Guide

### 8.1 Tracing from Logs to Code

Flowpilot uses the `tracing` crate. Key log messages and their source:

| Log Message | Source File | Line |
|---|---|---|
| `flowpilot starting` | `bins/flowpilot/src/main.rs` | 52 |
| `strategy enabled: grid/arb/lp/dca/alpha` | `bins/flowpilot/src/main.rs` (log_startup_banner) | 209-263 |
| `starting orchestrator` | `bins/flowpilot/src/orchestrator.rs` | 37 |
| `Scanned N candidates` | `crates/flowpilot-alpha/src/strategy.rs` | 97 |
| `Safety rejected` | `crates/flowpilot-alpha/src/strategy.rs` | 126-133 |
| `ENTERED <symbol>` | `crates/flowpilot-alpha/src/strategy.rs:251` or `crates/flowpilot-edge/src/strategy.rs:855` | |
| `EXITED <symbol>` | `crates/flowpilot-alpha/src/strategy.rs:337` | |
| `risk gate rejected` | `crates/flowpilot-alpha/src/strategy.rs:160` or `crates/flowpilot-edge/src/strategy.rs:623` | |
| `circuit breaker active` | `crates/flowpilot-edge/src/strategy.rs:503` | |
| `scanner failed` | `crates/flowpilot-edge/src/strategy.rs:532` | |
| `trigger order filled` | `crates/flowpilot-edge/src/strategy.rs:263` | |
| `trailing stop raised` | `crates/flowpilot-edge/src/strategy.rs:358` | |
| `age-expired position force-closed` | `crates/flowpilot-edge/src/strategy.rs:435` | |
| `risk manager initialized` | `crates/flowpilot-risk/src/lib.rs` | 69-75 |
| `recording trade in risk manager` | `crates/flowpilot-risk/src/lib.rs` | 151-158 |

### 8.2 Enabling Debug Logging

```bash
# All crates at debug level
RUST_LOG=debug cargo run -p flowpilot -- run --strategy edge

# Specific crate at debug, others at info
RUST_LOG=flowpilot_edge=debug,flowpilot_risk=debug cargo run -p flowpilot -- run --strategy edge

# Trace level for deep debugging (very verbose)
RUST_LOG=flowpilot_edge::strategy=trace cargo run -p flowpilot -- run --strategy edge
```

### 8.3 Inspecting Position State

Position JSON files are human-readable and can be inspected/edited:

```bash
# Edge positions
cat data/edge/edge_positions.json | jq '.[0]'

# Alpha positions
cat data/alpha_positions.json | jq '.[0]'
```

Key fields to check:
- `status`: `Open`, `PartiallyExited`, `NeedsExitPlacement`, `Closed(...)`
- `trigger_orders`: array of on-chain orders with `status` field
- `remaining_tokens`: how much is still held
- `pnl_pct`: current unrealized P&L

### 8.4 Testing Individual Components

Each crate has unit tests:

```bash
# Run all tests
cargo test --workspace

# Run tests for a specific crate
cargo test -p flowpilot-edge
cargo test -p flowpilot-alpha
cargo test -p flowpilot-risk

# Run a specific test
cargo test -p flowpilot-edge scoring::tests::anti_chase_1h_over_100
```

Many traits have `#[cfg_attr(test, automock)]` for `mockall`-based mocking in tests. See test files for examples.

---

## 9. Configuration Loading

**File:** `crates/flowpilot-core/src/config.rs`

`AppConfig::load(path)` does:
1. Read the TOML file
2. Load `.env` via `dotenvy`
3. Interpolate `${VAR_NAME}` placeholders with env var values
4. Parse into `AppConfig` struct via serde

All strategy sub-configs are `Option<T>` on `AppConfig`. A strategy only starts if its config section exists AND `enabled = true`.

Config field defaults are provided via serde default functions (e.g., `#[serde(default = "default_scan_interval")]`).
