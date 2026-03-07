# Design Decisions

Architecture Decision Records for the flowpilot trading platform.

Follow the template from `DOCUMENTATION_PROTOCOL.md` when adding new ADRs.

---

## ADR-001: rust_decimal::Decimal over f64 for Financial Math

**Status:** Accepted
**Date:** 2024-01-01
**Source:** `crates/flowpilot-core/src/types.rs`

### Context

flowpilot handles real money: order prices, trade quantities, fees, P&L, and
portfolio values. IEEE 754 floating-point arithmetic (f64) cannot represent most
decimal fractions exactly. For example, `0.1 + 0.2 != 0.3` in f64. On a $1000
portfolio, accumulated rounding errors across hundreds of trades can distort
P&L calculations, cause incorrect risk limit comparisons, and produce wrong tax
lot calculations.

Exchanges and DeFi protocols specify prices and quantities to a fixed number of
decimal places (typically 2-8). The natural representation is therefore decimal,
not binary floating point.

### Decision

All prices, quantities, fees, P&L values, and thresholds use `rust_decimal::Decimal`.
This is enforced by the type system: `Order.price`, `Trade.fee`, `Portfolio.total_value_usdt`,
`NewOrder.quantity`, and all config money fields are typed as `Decimal`.

The workspace-level memory rule captures this: "NEVER use f64 for money."

See `crates/flowpilot-core/src/types.rs:83-189` for `NewOrder`, `Order`, and
`Trade` definitions.

f64 is permitted only for non-financial signal metrics: `TokenCandidate.price_usd`,
`EdgeCandidate.organic_score`, etc. These come from external APIs and are used
for ranking/comparison, not accounting. See `crates/flowpilot-alpha/src/types.rs:22-43`.

### Rationale

- `rust_decimal::Decimal` uses base-10 representation, matching exchange and
  blockchain precision specifications exactly.
- The `rust_decimal_macros::dec!()` macro enables compile-time decimal literals
  (`dec!(0.001)`) with no runtime parsing overhead.
- The crate is well-maintained, serde-compatible, and supports all arithmetic
  operators through Rust's standard `Add`, `Sub`, `Mul`, `Div` traits.

Alternatives considered:
- **f64**: rejected due to rounding errors described above.
- **i64 fixed-point (lamports)**: would work for Solana on-chain math but
  complicates cross-exchange code where precision varies. Decimal is more legible.
- **bigdecimal**: heavier dependency with similar semantics; rust_decimal is
  faster and lighter.

### Consequences

- Slightly slower arithmetic than f64 (no hardware FPU path for Decimal).
- Decimal literals require `dec!()` macro or `.into()` conversions, adding minor
  verbosity.
- Eliminates entire class of rounding bugs in P&L and risk calculations.
- All config TOML values for money fields must be quoted strings (`"50.00"`)
  because TOML native floats would lose precision; serde_decimal deserializes
  them from string.

---

## ADR-002: Trait-Based Exchange/Strategy Abstraction

**Status:** Accepted
**Date:** 2024-01-01
**Source:** `crates/flowpilot-core/src/traits.rs`

### Context

flowpilot needs to support multiple exchange backends (Crypto.com CEX, Solana
DEXs, paper trading) and multiple strategies (grid, arb, LP, DCA, alpha, edge)
through the same orchestrator code. Without abstraction, the orchestrator would
have an `if live { ... } else { ... }` branch at every trade site, and adding
a new exchange would require touching strategy code.

Additionally, paper trading must exercise exactly the same code paths as live
trading to be meaningful for pre-production validation.

### Decision

Define `Exchange` and `Strategy` traits in `flowpilot-core` (the foundation crate).
All strategy logic is written against these traits. Implementations live in
separate crates:

- `Exchange` implemented by `CexClient` (flowpilot-exchange) and `PaperExchange`
  (flowpilot-paper). See `crates/flowpilot-core/src/traits.rs:17-40`.
- `Strategy` implemented by `GridStrategy`, `ArbStrategy`, `LpStrategy`,
  `DcaStrategy`, `AlphaStrategy`, `EdgeStrategy`.
- `RiskGate` implemented by `RiskManager` (flowpilot-risk).
- `Notifier` implemented by `TelegramNotifier` (flowpilot-notify).

The orchestrator (binary) receives `Box<dyn Exchange>` and `Vec<Box<dyn Strategy>>`
and is agnostic to the concrete types.

A `StrategyModifier` trait additionally allows cross-cutting behaviors
(trailing stops, time-based pauses, auto-rebalance triggers) to be composed
onto any strategy without modifying it. See `crates/flowpilot-core/src/traits.rs:230-248`.

### Rationale

- Clean dependency boundary: core crate has zero business logic, just contracts.
- Paper trading reuses 100% of strategy logic; only the `Exchange` implementation
  changes.
- New exchanges (e.g., a Binance adapter) or new strategies are additive — they
  implement the trait and plug into the existing orchestrator.
- Mockall-based mock implementations (`MockExchange`, `MockStrategy`) can be
  auto-generated from the traits for unit testing.

### Consequences

- `async_trait` crate required (Rust stable does not yet support async trait
  methods natively in all contexts; this is expected to be resolved as
  `async fn` in traits stabilizes).
- Dynamic dispatch (`Box<dyn Strategy>`) has a small runtime cost versus
  monomorphization. For a trading bot where each strategy tick takes tens of
  milliseconds, this is negligible.
- Adding a new method to `Exchange` or `Strategy` is a breaking change to all
  implementors — coordinate carefully.

---

## ADR-003: Jito Bundles for Solana MEV Protection

**Status:** Accepted
**Date:** 2024-01-01
**Source:** `crates/flowpilot-solana/src/jito.rs`

### Context

On Solana, DEX arbitrage transactions submitted to the public mempool are
vulnerable to sandwich attacks: a bot observes the pending swap, front-runs it
with a buy, lets the victim's swap execute (moving price against them), then
sells immediately after. This MEV extraction can consume most of the intended
profit from an arb trade.

Additionally, for time-sensitive arb opportunities, being able to submit directly
to block builders rather than gossiping through the validator network provides a
latency advantage.

### Decision

All on-chain trades in the arb strategy (and optionally other strategies) are
submitted via the Jito block engine as bundles. A bundle is an ordered set of
1-5 transactions that either all land in the same block or none do.

The key components in `crates/flowpilot-solana/src/jito.rs`:
- `JitoClient::build_bundle`: serializes and base58-encodes up to 5 transactions
- `JitoClient::send_bundle`: POSTs to `POST /api/v1/bundles` on the Jito block engine
- `JitoClient::get_bundle_status`: polls `getBundleStatuses` for confirmation
- `JitoClient::create_tip_instruction`: builds a SOL transfer to the Jito tip
  account `96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5`

The tip amount is configurable via `jito_tip_lamports` in `[arb]` config
(default: 10,000 lamports = 0.00001 SOL).

### Rationale

Jito is the dominant MEV infrastructure on Solana (70%+ of block production uses
Jito-Solana). Submitting bundles through Jito:
1. **Hides transactions from the public mempool** before inclusion (sandwich protection)
2. **Guarantees atomicity**: swap either fully executes or is never on-chain
3. **Prioritizes inclusion** via tip, competitive with other searchers

Alternatives considered:
- **Bloxroute**: requires additional account setup and higher fees. Jito is now the
  standard and simpler to integrate.
- **Priority fees only (no bundle)**: does not hide from mempool; still vulnerable
  to sandwich attacks.

### Consequences

- Every arb execution requires a SOL tip payment (currently ~$0.0001 at typical
  tip levels). Tips are a fixed cost that must be subtracted from profit estimates.
- Bundles may fail if a competing bundle from another searcher wins the slot. This
  is expected; the strategy retries on the next scan interval.
- Bundle max size is 5 transactions. Complex multi-hop arbs may need to restructure
  if they exceed this.
- Requires a live `jito_block_engine_url` in `[solana]` config.

---

## ADR-004: Arithmetic vs Geometric Grid Spacing

**Status:** Accepted
**Date:** 2024-01-01
**Source:** `crates/flowpilot-grid/src/grid.rs`

### Context

A grid trading strategy places orders at evenly spaced price levels. "Even
spacing" can be defined in two ways:

1. **Arithmetic**: equal absolute price gaps between levels (`$200 apart`)
2. **Geometric**: equal percentage gaps between levels (`0.5% apart`)

Neither is universally better; the choice depends on asset volatility and the
price range width.

### Decision

Both modes are supported, selected via `grid_type = "arithmetic"` or
`grid_type = "geometric"` in `[grid]` config. The `calculate_grid_levels` function
dispatches to the appropriate implementation.

Implementation in `crates/flowpilot-grid/src/grid.rs:21-94`:

**Arithmetic** (`calculate_arithmetic_prices`):
```
step = (upper - lower) / count
level[i] = lower + i * step
```

**Geometric** (`calculate_geometric_prices`):
```
ratio = (upper / lower) ^ (1 / count)
level[i] = lower * ratio ^ i
```

The geometric computation uses `f64` internally (for `powf`) then converts back
to `Decimal`. This is acceptable because grid price levels have bounded precision
(price_precision digits), and the rounding from f64 is smaller than the tick size.

### Rationale

- **Arithmetic** is simpler to reason about and is more appropriate when the price
  range is narrow (< 10%) and the asset is low-volatility. Each grid level captures
  the same absolute dollar spread.
- **Geometric** is better for wide price ranges or volatile assets. Equal percentage
  steps mean more orders are clustered near the current price (where fills are most
  likely), while fewer orders sit at the extremes.
- Supporting both without a mandatory choice respects the user's market view.

### Consequences

- Users must understand the difference and choose appropriately. The README and
  `docs/TRADING_FUNDAMENTALS.md` document the trade-off.
- Geometric grids require f64 for the exponentiation step (no native `powf` on
  `Decimal`). The known imprecision is documented in the source with a comment.
- Both modes share the same `GridLevel` type and the same order placement logic.

---

## ADR-005: Pre-Order Risk Gate Architecture

**Status:** Accepted
**Date:** 2024-01-01
**Source:** `crates/flowpilot-risk/src/lib.rs`

### Context

flowpilot runs multiple strategies simultaneously, each placing orders
independently. Without a central enforcement point, a strategy bug, runaway
loop, or adverse market move could deplete the entire account before any
human intervention. The risk management layer must be:

1. **Universal**: every order from every strategy must pass through it, with no
   bypass possible.
2. **Centralized**: a single source of truth for position sizes and daily loss.
3. **Composable**: different strategies can have different limits without
   duplicating logic.

### Decision

The `RiskGate` trait in `crates/flowpilot-core/src/traits.rs:73-89` defines a
mandatory interface. The single implementation, `RiskManager` in
`crates/flowpilot-risk/src/lib.rs`, is shared via `Arc<RwLock<RiskManager>>` across
all strategies.

`check_order` applies a 5-step gate in order
(`crates/flowpilot-risk/src/lib.rs:103-147`):

1. **Circuit breaker**: reject all orders if the breaker is active
2. **Daily loss limit**: reject if realized losses today exceed `daily_loss_limit`
3. **Open orders limit**: reject if open order count exceeds `max_open_orders`
4. **Position size limit**: reduce quantity or reject if position would exceed
   `max_position_pct` of portfolio value
5. **Stop losses**: reject if any registered stop-loss threshold is triggered

Circuit breaker implementation is in `crates/flowpilot-risk/src/circuit_breaker.rs`.
The breaker trips when `portfolio.current_drawdown_pct >= max_drawdown_pct` and
holds for `circuit_breaker_cooldown_secs` before checking if drawdown has recovered.

### Rationale

Pre-order validation (rather than post-order cleanup) is the only reliable
approach when exchanges do not expose conditional order types. Checking after
placement would require cancellation, which introduces race conditions.

Centralizing limits in one `RiskManager` instead of per-strategy checks ensures:
- A single config section (`[risk]`) governs all strategies uniformly
- Strategies cannot accidentally bypass limits through redundant checks
- Daily loss accumulates across strategies (not per-strategy)

### Consequences

- Every order placement requires an async `check_order` call; adds ~microseconds
  of latency. Negligible for trading strategies with tick intervals measured in
  seconds.
- The `RwLock` on `RiskManager` could be a contention point if many strategies
  attempt to place orders simultaneously. In practice, order placement is rare
  relative to tick intervals.
- `record_trade` must be called after every fill to keep the position tracker
  accurate. Missed calls lead to incorrect position size limits.

---

## ADR-006: Signal-Driven Strategies with Trait-Based Dependency Injection

**Status:** Accepted
**Date:** 2024-12-01
**Source:** `crates/flowpilot-alpha/src/types.rs`, `crates/flowpilot-edge/src/types.rs`

### Context

Alpha and Edge strategies depend on three external services: a token scanner
(Jupiter/DexScreener HTTP APIs), a safety gate (Tokensafe for alpha, RugCheck +
bundler detection for edge), and a swap executor (Jupiter Ultra API / on-chain
transactions). These services are expensive to call in tests and have rate limits
that make repeated real calls impractical in CI.

Without dependency injection, tests would either hit real APIs (slow, flaky,
rate-limited) or require complex HTTP mocking.

### Decision

Each service is abstracted behind a trait defined in the strategy's `types.rs`:

**Alpha** (`crates/flowpilot-alpha/src/types.rs:170-193`):
- `TokenScanner`: `scan() -> Vec<TokenCandidate>`
- `SafetyGate`: `check_token(mint) -> SafetyCheck`
- `SwapExecutor`: `execute_swap(order)`, `get_price(mint)`

**Edge** (`crates/flowpilot-edge/src/types.rs:266-335`):
- `TokenScanner`: `scan() -> Vec<EdgeCandidate>`
- `SafetyGate`: `check(mint, candidate) -> SafetyResult`
- `SwapExecutor`: same as alpha
- `TriggerManager`: `place_graduated_exits`, `update_trailing_stop`, etc.

All traits are annotated with `#[cfg_attr(test, automock)]`, enabling `mockall`
to auto-generate mock implementations for unit tests.

`AlphaStrategy` and `EdgeStrategy` receive `Box<dyn Trait>` for each dependency
in their constructors, following standard dependency injection.

### Rationale

- Mockall mocks are generated at compile time and type-checked, giving confidence
  that tests exercise real code paths.
- Live implementations (`AlphaScanner`, `TokensafeClient` (alpha), `EdgeSafetyGate`
  (edge), `JupiterUltraExecutor`, `EdgeTriggerManager`) are in separate files,
  keeping strategy logic clean.
- `PaperExecutor` and `PaperTriggerManager` in `crates/flowpilot-edge/src/paper.rs`
  provide a paper-mode implementation that simulates execution without hitting
  the blockchain.

### Consequences

- `Box<dyn Trait>` requires heap allocation and dynamic dispatch. For strategies
  with tick intervals of minutes, this is immaterial.
- Adding a new method to `TokenScanner` or `SwapExecutor` is a breaking change
  to all implementations (including the mockall-generated ones — regenerate with
  `cargo test`).
- The local trait definitions in each strategy crate (rather than in `flowpilot-core`)
  mean edge and alpha have independent trait hierarchies. This was deliberate:
  the traits reflect the specific needs of each strategy rather than a forced
  shared abstraction.

---

## ADR-007: 4-Layer Safety Gate for Edge Trading

**Status:** Accepted (revised from Triple Safety Gate)
**Date:** 2024-12-01 (revised 2026-03-06)
**Source:** `crates/flowpilot-edge/src/safety.rs`

### Context

Signal-driven token trading on Solana is extremely high-risk. Newly launched
tokens frequently exhibit:
- **Rug pulls**: developer drains liquidity pool shortly after launch
- **Honeypots**: tokens that can be bought but not sold (sell reverts)
- **Mint authority active**: developer can mint unlimited new tokens, diluting
  existing holders
- **Wash trading**: artificial volume from bots, making the token appear popular
- **Bundled launches**: coordinated buys from the same deployer to simulate demand

A single safety check is insufficient because each data source has blind spots.
Jupiter Shield is fast but may miss novel attack vectors. RugCheck provides deep
on-chain analysis but may be temporarily unavailable. On-chain audit fields
(mint/freeze authority) are authoritative but only catch one attack vector.
Bundler detection catches coordinated launches that other layers miss.

### Decision

Four independent safety layers, all of which must pass before a trade is
executed. Implementation in `crates/flowpilot-edge/src/safety.rs`:

**Layer 1 — Jupiter Shield** (`check_jupiter_shield`):
Fast HTTP check via `GET /ultra/v1/shield?mints={mint}`. Returns a list of
warning strings. Any warning fails the gate. Uses `api.jup.ag` (with API key)
or `lite-api.jup.ag` (without). Treats HTTP errors as failures.

**Layer 2 — Token API audit fields** (`check_audit_fields`):
Reads `audit_mint_disabled` and `audit_freeze_disabled` from the `EdgeCandidate`
struct (populated during scanning from Jupiter Token API). Both must be `Some(true)`
for the gate to pass. Exception: if `organic_score > 80.0`, this gate is relaxed
(high organic activity is a strong signal of a legitimate token).

**Layer 3 — RugCheck** (`check_rugcheck`):
Free on-chain risk analysis via `GET https://api.rugcheck.xyz/v1/tokens/{mint}/report/summary`.
Checks for danger-level risks: authority status, LP lock, holder concentration.
No API key required, no rate limit. Gate passes if the token has no danger-level
risks flagged. Fail-closed: API errors block the token (conservative).

**Layer 4 — Bundler detection** (`check_bundler`):
Solana Tracker bundler concentration check. Detects tokens where a high
percentage of early buys came from coordinated bundler wallets. Fail-open:
API errors skip this check (bundler data is supplementary, not critical).

Composite decision: `is_safe = shield_ok && audit_ok && rugcheck_ok && bundler_ok`.

### Rationale

Defense in depth: an attacker who can fool one layer still fails the others.
The four layers have complementary coverage:
- Shield: warnings from Jupiter's reputation system (fast, broad)
- Audit: on-chain state (most authoritative, no API dependency)
- RugCheck: deep on-chain risk analysis (free, no key required, checks
  authorities, LP lock, holder distribution)
- Bundler: catches coordinated launch patterns that on-chain state alone
  cannot detect

RugCheck replaced Tokensafe (used in the original 3-layer gate) because:
- RugCheck is free with no API key requirement
- No rate limiting, eliminating the 6-second throttle bottleneck
- Provides comparable coverage for danger-level risks

### Consequences

- Four checks per candidate adds latency but no rate-limit bottleneck
  (RugCheck has no rate limit, unlike the former Tokensafe 6-second throttle).
  Acceptable given the scanner tick interval is minutes.
- If RugCheck is unavailable, tokens are rejected (fail-closed). This may
  cause the strategy to sit idle during RugCheck outages.
- Bundler detection is fail-open: if Solana Tracker is unavailable, this
  check is skipped. This is intentional — bundler data is supplementary.
- The audit field exception for `organic_score > 80.0` is a judgment call:
  high organic activity is a proxy for legitimacy but is not a guarantee.
  Lower the threshold or remove the exception for stricter operation.
