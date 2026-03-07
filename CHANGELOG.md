# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## How to add entries

When making changes, add an entry under `[Unreleased]` in the appropriate section:
- **Added** for new features
- **Changed** for changes in existing functionality
- **Fixed** for bug fixes
- **Security** for vulnerability fixes
- **Removed** for removed features
- **Deprecated** for soon-to-be removed features

When releasing, move `[Unreleased]` entries to a new version heading with the date.

## [Unreleased]

## [0.1.0] - 2026-03-04

### Added

- **Core framework**: 17-crate Rust workspace with trait-based architecture (`Strategy`, `Exchange`, `RiskGate`, `Notifier`, `StrategyModifier`)
- **Grid trading strategy** (`flowpilot-grid`): arithmetic and geometric grid placement, backtesting support
- **Arbitrage strategy** (`flowpilot-arb`): Solana DEX arbitrage with Jupiter routing and Jito bundle submission
- **LP management** (`flowpilot-lp`): Orca Whirlpool concentrated liquidity positions, impermanent loss tracking, fee compounding, and multiple rebalance strategies (centered, fee-aware, volatility-adaptive)
- **DCA strategy** (`flowpilot-dca`): dollar-cost averaging with configurable intervals and price bounds
- **Alpha signal strategy** (`flowpilot-alpha`): 8-step tick cycle (scan, filter, budget, safety, enter, monitor, exit, save) with Jupiter Token API + DexScreener scanning, Tokensafe safety gate, Jupiter Ultra execution
- **Edge signal strategy** (`flowpilot-edge`): 6-step tick cycle with multi-source scoring (8-factor weighted), 4-layer safety gate (Jupiter Shield + audit + RugCheck + bundler detection), on-chain graduated exits (TP1/TP2/TP3 + trailing stop) via Jupiter Trigger API, copy trading support, paper mode
- **Risk management** (`flowpilot-risk`): 5-step order gate (circuit breaker, daily loss, open orders, position size, stop-loss), portfolio drawdown circuit breaker with cooldown
- **P&L tracking** (`flowpilot-pnl`): SQLite-backed trade persistence, realized P&L, win/loss tracking
- **Analytics** (`flowpilot-analytics`): performance metrics (win rate, profit factor, expectancy), trade export (CSV/JSON), Form 8949 tax report generation (FIFO/LIFO/HIFO)
- **Paper trading** (`flowpilot-paper`): simulated exchange using real price feeds, zero-risk testing
- **Solana integration** (`flowpilot-solana`): RPC client, Jito bundle builder/submitter, wallet management, Jupiter Ultra swap execution
- **Telegram notifications** (`flowpilot-notify`): alerts, trade notifications, daily reports
- **REST API + WebSocket** (`flowpilot-api`, `flowpilot-web`): Axum-based server with JWT auth, real-time updates, LP/grid/arb/status command bus
- **CLI** (`bins/flowpilot`): commands for `run`, `status`, `backtest`, `lp`, `bot`, `server`, `export`, `metrics`, `tax-report`
- **Configuration**: TOML-based config with `${ENV_VAR}` interpolation, `.env` secrets loading

### Changed

- Renamed all `get_*` methods to idiomatic Rust style (e.g., `get_balance` -> `balance`) across all crates
- Renamed `compute_*` functions to `calculate_*` in grid crate
- Normalized `_usdt` suffixes to `_usd` in API response types
- Added unit suffixes to monetary and duration config fields for clarity

### Fixed

- Token decimal normalization in alpha and edge strategies (Jupiter returns raw lamports)
- Risk gate wired into alpha and edge strategy entry flows
- Made safety check optional (configurable per strategy)
- Resolved clippy warnings, dependency issues, and test failures from audit

### Security

- All financial calculations use `rust_decimal::Decimal` (never `f64` for money)
- Risk gate enforced before every order placement
- Secrets (`.env`, keypair files, `production.toml`) excluded via `.gitignore`
- Paper mode defaults to `true` for edge strategy; `mode = "paper"` is the global default
