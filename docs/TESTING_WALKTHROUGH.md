# flowpilot Manual Testing Walkthrough

Step-by-step guide for manually verifying every CLI command, feature, and config option.

---

## Table of Contents

1. [Prerequisites & Build Verification](#1-prerequisites--build-verification)
2. [Setup Script](#2-setup-script)
3. [CLI Help & Discovery](#3-cli-help--discovery)
4. [Config Validation & Error Cases](#4-config-validation--error-cases)
5. [Paper Trading — Grid Strategy](#5-paper-trading--grid-strategy)
6. [Paper Trading — Arb Strategy](#6-paper-trading--arb-strategy)
7. [Paper Trading — Both Strategies](#7-paper-trading--both-strategies)
8. [Status Command](#8-status-command)
9. [Backtest Command](#9-backtest-command)
10. [Telegram Notifications (Optional)](#10-telegram-notifications-optional)
11. [Graceful Shutdown](#11-graceful-shutdown)
12. [Systemd Service (Production)](#12-systemd-service-production)
13. [Environment Variable Override](#13-environment-variable-override)
14. [Checklist Summary](#14-checklist-summary)

---

## 1. Prerequisites & Build Verification

### 1.1 Check Rust toolchain

```bash
rustc --version
cargo --version
```

Minimum required: stable Rust (edition 2021). The setup script will abort if `cargo` is not found.

### 1.2 Clean build

```bash
cargo build --workspace
```

**Expected:** compiles with zero errors. All crates (`flowpilot-core`, `flowpilot-grid`, `flowpilot-arb`, `flowpilot-exchange`, `flowpilot-paper`, `flowpilot-pnl`, `flowpilot-risk`, `flowpilot-notify`, `flowpilot-solana`, `flowpilot`) build successfully.

### 1.3 Run tests

```bash
cargo test --workspace
```

**Expected:** all tests pass, zero failures. (As of writing: 207 tests — run `cargo test --workspace 2>&1 | grep "^test result"` to get the current count.)

### 1.4 Lint check

```bash
cargo clippy --workspace -- -D warnings
```

**Expected:** zero warnings, zero errors.

### 1.5 Format check

```bash
cargo fmt --all -- --check
```

**Expected:** no formatting differences. Exit code 0.

---

## 2. Setup Script

### 2.1 Run the interactive setup

```bash
./scripts/setup.sh
```

The script walks through these steps:

1. **Prerequisite check** — verifies `cargo` is installed, prints the Rust version.
2. **Environment configuration** — if `.env` does not exist, copies `.env.example` to `.env` and prompts:
   - `Enter your CEX API key (or press Enter to skip):` — Crypto.com Exchange API key.
   - `Enter your CEX secret key (or press Enter to skip):` — secret key (hidden input).
   - `Set up Telegram notifications? [y/N]:` — if yes, prompts for bot token and chat ID.
3. **Build** — runs `cargo build --release`.
4. **Tests** — runs `cargo test --workspace`.
5. **Done** — prints next-steps guidance.

### 2.2 Verify outputs

| Check | How to verify |
|---|---|
| `.env` file created | `cat .env` — should contain `CEX_API_KEY`, `CEX_SECRET_KEY`, `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID`, `SOLANA_KEYPAIR_PATH` |
| Release binary built | `ls target/release/flowpilot` |
| Tests passed | Script output shows `[+] All tests passed.` |

### 2.3 Re-running setup

If `.env` already exists the script prints:

```
[!] .env already exists. Skipping creation.
    Edit /path/to/.env manually if you need to change credentials.
```

---

## 3. CLI Help & Discovery

### 3.1 Top-level help

```bash
cargo run -p flowpilot -- --help
```

**Expected output (structure):**

```
Automated grid & arbitrage crypto trading bot

Usage: flowpilot <COMMAND>

Commands:
  run       Run the trading bot
  status    Show trade history and P&L summary from the database
  backtest  Run a grid backtest on historical price data
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

### 3.2 Run subcommand help

```bash
cargo run -p flowpilot -- run --help
```

**Expected flags:**

| Flag | Short | Default | Description |
|---|---|---|---|
| `--config <CONFIG>` | `-c` | `config/default.toml` | Path to TOML config file |
| `--paper` | — | `false` | Run in paper trading mode (overrides config) |
| `--strategy <STRATEGY>` | `-s` | `both` | Which strategy to run (`grid`, `arb`, `both`) |

### 3.3 Status subcommand help

```bash
cargo run -p flowpilot -- status --help
```

**Expected flags:**

| Flag | Default | Description |
|---|---|---|
| `--db <DB>` | `data/flowpilot.db` | Path to SQLite database file |

### 3.4 Backtest subcommand help

```bash
cargo run -p flowpilot -- backtest --help
```

**Expected flags:**

| Flag | Short | Default | Description |
|---|---|---|---|
| `--config <CONFIG>` | `-c` | `config/default.toml` | Path to TOML config file |
| `--prices <PRICES>` | `-p` | *(required)* | Path to CSV file with timestamp,price columns |

---

## 4. Config Validation & Error Cases

> **Prerequisite:** A `.env` file must exist with placeholder values so that `${CEX_API_KEY}` and other env var references resolve during config loading. If you haven't run `./scripts/setup.sh`, copy the example: `cp .env.example .env`

Each test uses a deliberately broken config. Create a temporary test config and modify as needed, or use inline overrides.

### 4.1 Missing config file

```bash
cargo run -p flowpilot -- run --config nonexistent.toml
```

**Expected error:**

```
failed to read config file nonexistent.toml: No such file or directory (os error 2)
```

### 4.2 Invalid TOML

Create `config/bad.toml`:

```toml
this is not valid [toml
```

```bash
cargo run -p flowpilot -- run --config config/bad.toml
```

**Expected:** TOML parse error with line/column information.

### 4.3 Missing .env (no CEX keys)

Remove or rename `.env`, then run with the default config that references `${CEX_API_KEY}`:

```bash
mv .env .env.bak
env -u CEX_API_KEY -u CEX_SECRET_KEY -u TELEGRAM_BOT_TOKEN -u TELEGRAM_CHAT_ID -u SOLANA_KEYPAIR_PATH \
    cargo run -p flowpilot -- run --config config/default.toml
mv .env.bak .env
```

> **Note:** You must also unset the env vars (`env -u ...`) because if they were previously loaded into the shell by dotenvy or `source .env`, removing the file alone is not enough.

**Expected stderr hint:**

```
hint: no .env file found. Copy .env.example to .env and fill in your secrets:
  cp .env.example .env
```

**Expected error:**

```
Error: missing environment variable: <VAR_NAME> (add <VAR_NAME>=<value> to your .env file)
```

> **Note:** Environment variable interpolation runs on the raw config text *before* TOML parsing — including comments. The first missing `${VAR}` encountered may not be `CEX_API_KEY` if commented-out sections (e.g., `[telegram]`) reference other variables that appear earlier in the file.

### 4.4 grid_count < 2

Create `config/test_grid_count.toml` (copy of paper.toml with `grid_count = 1`):

```bash
sed 's/grid_count = 10/grid_count = 1/' config/paper.toml > config/test_grid_count.toml
cargo run -p flowpilot -- run --config config/test_grid_count.toml --paper
rm config/test_grid_count.toml
```

**Expected error:**

```
grid_count must be at least 2
```

### 4.5 upper_price < lower_price

Create a config with `upper_price = "40000"` and `lower_price = "48000"`:

```bash
sed 's/upper_price = "52000"/upper_price = "40000"/' config/paper.toml > config/test_prices.toml
cargo run -p flowpilot -- run --config config/test_prices.toml --paper
rm config/test_prices.toml
```

**Expected error:**

```
grid lower_price must be less than upper_price
```

### 4.6 max_drawdown_pct out of range

Create a config with `max_drawdown_pct = "150"`:

```bash
sed 's/max_drawdown_pct = "20"/max_drawdown_pct = "150"/' config/paper.toml > config/test_drawdown.toml
cargo run -p flowpilot -- run --config config/test_drawdown.toml --paper
rm config/test_drawdown.toml
```

**Expected error:**

```
max_drawdown_pct must be between 0 and 100
```

### 4.7 max_drawdown_pct = 0 (boundary)

The validation uses `<=` (strictly greater than 0 is required), so 0 is rejected.

```bash
sed 's/max_drawdown_pct = "20"/max_drawdown_pct = "0"/' config/paper.toml > config/test_dd_zero.toml
cargo run -p flowpilot -- run --config config/test_dd_zero.toml --paper
rm config/test_dd_zero.toml
```

**Expected error:**

```
max_drawdown_pct must be between 0 and 100
```

> **Note:** The valid range is (0, 100] — zero is excluded, 100 is included.

### 4.8 Low grid_count warning

```bash
sed 's/grid_count = 10/grid_count = 3/' config/paper.toml > config/test_low_grid.toml
cargo run -p flowpilot -- run --config config/test_low_grid.toml --paper
```

**Expected stderr warning (non-fatal — bot still starts):**

```
warning: grid_count=3 is low; consider at least 5 levels for meaningful grid spacing
```

Clean up: `rm config/test_low_grid.toml`

---

## 5. Paper Trading — Grid Strategy

### 5.1 Start grid-only paper trading

```bash
cargo run -p flowpilot -- run --config config/paper.toml --paper --strategy grid
```

### 5.2 Verify startup log sequence

> **Note:** Log output uses `tracing` structured fields. The exact formatting (timestamps, ANSI colors, field ordering) depends on the subscriber configuration and `RUST_LOG` level. The key/value pairs shown below will be present but may appear in a slightly different visual layout than shown.

The following log lines should appear in order:

```
INFO  flowpilot_bot: flowpilot starting  mode=Paper config_path="config/paper.toml"
INFO  flowpilot_bot: --- startup summary ---
INFO  flowpilot_bot: strategy enabled: grid  pair="BTC/USDT" range="48000..52000" levels=10 investment=200
INFO  flowpilot_bot: risk limits  max_drawdown_pct=20 daily_loss_limit=100 max_open_orders=50
INFO  flowpilot_bot: telegram notifications: disabled
INFO  flowpilot_bot: --- end summary ---
INFO  flowpilot_bot::orchestrator: starting orchestrator  mode=Paper
WARN  flowpilot_bot::orchestrator: no telegram config - notifications disabled
INFO  flowpilot_bot::orchestrator: trade store initialized  db_path="data/paper.db"
INFO  flowpilot_bot::orchestrator: grid strategy enabled  pair="BTC/USDT"
INFO  flowpilot_bot::orchestrator: initializing strategy  name=<strategy_name>
INFO  flowpilot_bot::orchestrator: starting strategy  strategy=<strategy_name>
```

### 5.3 Verify graceful shutdown

Press **Ctrl+C** (sends SIGINT). Expected log lines:

```
INFO  flowpilot_bot::orchestrator: received SIGINT, initiating graceful shutdown
INFO  flowpilot_bot::orchestrator: strategy exited normally  strategy=<name>
INFO  flowpilot_bot::orchestrator: tearing down strategy  strategy=<name>
INFO  flowpilot_bot::orchestrator: all strategies stopped, orchestrator exiting
```

Process should exit with code 0.

---

## 6. Paper Trading — Arb Strategy

### 6.1 Without Solana config (expected warning)

Using the default `paper.toml` where arb is disabled:

```bash
cargo run -p flowpilot -- run --config config/paper.toml --paper --strategy arb
```

**Expected:** since arb `enabled = false` in paper.toml, the bot logs:

```
WARN  flowpilot_bot::orchestrator: no strategies enabled, nothing to do
```

And exits cleanly.

### 6.2 With arb enabled but no solana section

Create a test config enabling arb but with no `[solana]` section:

```bash
cp config/paper.toml config/test_arb.toml
```

Edit `config/test_arb.toml` — set `[arb]` section to `enabled = true` and add at least one token pair. Leave `[solana]` commented out.

```bash
cargo run -p flowpilot -- run --config config/test_arb.toml --paper --strategy arb
```

**Expected warning:**

```
WARN  flowpilot_bot::orchestrator: arb strategy enabled but no solana config
WARN  flowpilot_bot::orchestrator: no strategies enabled, nothing to do
```

Clean up: `rm config/test_arb.toml`

---

## 7. Paper Trading — Both Strategies

```bash
cargo run -p flowpilot -- run --config config/paper.toml --paper --strategy both
```

**Expected:** with the default paper.toml (grid enabled, arb disabled), only the grid strategy starts. The startup summary shows:

```
INFO  flowpilot_bot: strategy enabled: grid  pair="BTC/USDT" ...
```

No arb strategy line appears because `arb.enabled = false`.

To test *both* strategies actually running, you need a config with both `[grid]` enabled and `[arb]` enabled plus a valid `[solana]` section.

---

## 8. Status Command

### 8.1 After paper trading (with data)

Run the bot in paper mode for a while to generate trades in `data/paper.db`, then:

```bash
cargo run -p flowpilot -- status --db data/paper.db
```

**Expected output format:**

```
=== flowpilot status ===
Database:      data/paper.db
Total trades:  <number>
Realized P&L:  <decimal>
Fees paid:     <decimal>
Win rate:      <percentage>%
  Wins:        <number>
  Losses:      <number>
```

### 8.2 Default database path

```bash
cargo run -p flowpilot -- status
```

Uses the default path `data/flowpilot.db`.

### 8.3 Non-existent database

```bash
cargo run -p flowpilot -- status --db data/nonexistent.db
```

**Expected error:**

```
failed to open database at data/nonexistent.db: <sqlite error>
```

---

## 9. Backtest Command

### 9.1 Create sample price data

Create `test_prices.csv`:

```csv
timestamp,price
2024-01-01T00:00:00Z,49000
2024-01-01T01:00:00Z,49200
2024-01-01T02:00:00Z,49500
2024-01-01T03:00:00Z,50000
2024-01-01T04:00:00Z,50500
2024-01-01T05:00:00Z,51000
2024-01-01T06:00:00Z,50800
2024-01-01T07:00:00Z,50200
2024-01-01T08:00:00Z,49800
2024-01-01T09:00:00Z,49500
2024-01-01T10:00:00Z,49000
2024-01-01T11:00:00Z,48500
2024-01-01T12:00:00Z,48200
2024-01-01T13:00:00Z,48500
2024-01-01T14:00:00Z,49000
2024-01-01T15:00:00Z,49500
2024-01-01T16:00:00Z,50000
2024-01-01T17:00:00Z,50500
2024-01-01T18:00:00Z,51000
2024-01-01T19:00:00Z,51500
2024-01-01T20:00:00Z,51800
2024-01-01T21:00:00Z,51200
2024-01-01T22:00:00Z,50500
2024-01-01T23:00:00Z,50000
```

### 9.2 Run backtest

```bash
cargo run -p flowpilot -- backtest --config config/default.toml --prices test_prices.csv
```

**Expected output:**

```
Running backtest: 24 price ticks, pair BTC/USDT
=== backtest results ===
Total P&L:           <decimal>
Round trips:         <number>
Buy fills:           <number>
Sell fills:          <number>
Max unrealized loss: <decimal>
Final holdings:      <decimal>
```

### 9.3 Empty CSV

Create `empty.csv` with only the header:

```csv
timestamp,price
```

```bash
cargo run -p flowpilot -- backtest --config config/default.toml --prices empty.csv
```

**Expected error:**

```
no price data found in empty.csv
```

### 9.4 Malformed CSV

Create `bad.csv`:

```csv
timestamp,price
2024-01-01T00:00:00Z
2024-01-01T01:00:00Z,not_a_number
```

```bash
cargo run -p flowpilot -- backtest --config config/default.toml --prices bad.csv
```

**Expected errors (one of):**

- `line 2: expected 'timestamp,price', got '2024-01-01T00:00:00Z'`
- `line 3: invalid price 'not_a_number': ...`

### 9.5 Missing prices file

```bash
cargo run -p flowpilot -- backtest --config config/default.toml --prices nonexistent.csv
```

**Expected error:**

```
failed to read prices CSV nonexistent.csv: No such file or directory (os error 2)
```

### 9.6 Config without [grid] section

If the config has no `[grid]` section:

**Expected error:**

```
config has no [grid] section; backtest requires grid config
```

### 9.7 Clean up

```bash
rm -f test_prices.csv empty.csv bad.csv
```

---

## 10. Telegram Notifications (Optional)

### 10.1 Create a Telegram bot

1. Open Telegram and message [@BotFather](https://t.me/BotFather).
2. Send `/newbot` and follow the prompts.
3. Copy the bot token (format: `123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11`).

### 10.2 Get your chat ID

1. Message your new bot (send any message like `/start`).
2. Visit `https://api.telegram.org/bot<YOUR_TOKEN>/getUpdates` in a browser.
3. Find `"chat":{"id":<number>}` — that number is your chat ID.

### 10.3 Configure

Add to `.env`:

```
TELEGRAM_BOT_TOKEN=<your_token>
TELEGRAM_CHAT_ID=<your_chat_id>
```

Uncomment the `[telegram]` section in your config file:

```toml
[telegram]
bot_token = "${TELEGRAM_BOT_TOKEN}"
chat_id = <your_chat_id>       # numeric, not interpolated
alert_on_trade = true
alert_on_error = true
daily_report_hour_utc = 0
```

### 10.4 Verify startup alert

```bash
cargo run -p flowpilot -- run --config config/default.toml --paper
```

**Expected in Telegram:** message with title **"Bot Starting"** and body `flowpilot starting in Paper mode`.

**Expected in logs:**

```
INFO  flowpilot_bot: telegram notifications: enabled
```

### 10.5 Verify shutdown alert

Press **Ctrl+C**.

**Expected in Telegram:** message with title **"Shutting Down"** and body `SIGINT received`.

---

## 11. Graceful Shutdown

### 11.1 Start any paper trading mode

```bash
cargo run -p flowpilot -- run --paper --strategy grid
```

### 11.2 Send SIGINT

Press **Ctrl+C** once.

### 11.3 Verify shutdown sequence

The following log lines must appear in order:

```
INFO  flowpilot_bot::orchestrator: received SIGINT, initiating graceful shutdown
INFO  flowpilot_bot::orchestrator: strategy exited normally  strategy=<name>
INFO  flowpilot_bot::orchestrator: tearing down strategy  strategy=<name>
INFO  flowpilot_bot::orchestrator: all strategies stopped, orchestrator exiting
```

### 11.4 Verify clean exit

The process exits with code 0:

```bash
echo $?
# Expected: 0
```

---

## 12. Systemd Service (Production)

### 12.1 Prepare installation directory

```bash
sudo mkdir -p /opt/flowpilot/data
sudo useradd -r -s /usr/sbin/nologin flowpilot || true
sudo chown -R flowpilot:flowpilot /opt/flowpilot
```

Copy the release binary, config, and .env to `/opt/flowpilot/`.

### 12.2 Install the service

```bash
sudo cp scripts/flowpilot.service /etc/systemd/system/
sudo systemctl daemon-reload
```

Review the service file paths — key settings:

| Directive | Value |
|---|---|
| `WorkingDirectory` | `/opt/flowpilot` |
| `ExecStart` | `/opt/flowpilot/target/release/flowpilot run --config /opt/flowpilot/config/default.toml` |
| `EnvironmentFile` | `/opt/flowpilot/.env` |
| `User` | `flowpilot` |
| `KillSignal` | `SIGTERM` |
| `TimeoutStopSec` | `30` |
| `ReadWritePaths` | `/opt/flowpilot/data` |

### 12.3 Start and verify

```bash
sudo systemctl start flowpilot
sudo systemctl status flowpilot
```

**Expected:** `Active: active (running)`.

Check logs:

```bash
journalctl -u flowpilot -f
```

### 12.4 Stop and verify graceful shutdown

```bash
sudo systemctl stop flowpilot
journalctl -u flowpilot --since "1 minute ago"
```

**Expected:** the same graceful shutdown log sequence as in [Section 11](#11-graceful-shutdown).

### 12.5 Enable on boot

```bash
sudo systemctl enable flowpilot
```

---

## 13. Environment Variable Override

### 13.1 Override log level

```bash
RUST_LOG=debug cargo run -p flowpilot -- run --paper --strategy grid
```

**Expected:** significantly more verbose output. Debug-level log lines appear with module paths and detailed internal state.

### 13.2 Paper flag overrides config mode

Even if `config/default.toml` has `mode = "paper"`, explicitly test that the `--paper` flag works by creating a config with `mode = "live"`:

```bash
sed 's/mode = "paper"/mode = "live"/' config/paper.toml > config/test_override.toml
cargo run -p flowpilot -- run --config config/test_override.toml --paper --strategy grid
```

**Expected startup log:**

```
INFO  flowpilot_bot: flowpilot starting  mode=Paper ...
```

The mode should show `Paper`, not `Live`, confirming the `--paper` flag overrides the config.

Clean up: `rm config/test_override.toml`

---

## 14. Checklist Summary

Copy this table for manual tracking during a test run.

| # | Test | Command | Pass/Fail |
|---|---|---|---|
| 1.1 | Rust toolchain | `rustc --version` | |
| 1.2 | Clean build | `cargo build --workspace` | |
| 1.3 | All tests pass | `cargo test --workspace` | |
| 1.4 | Clippy clean | `cargo clippy --workspace -- -D warnings` | |
| 1.5 | Format check | `cargo fmt --all -- --check` | |
| 2.1 | Setup script | `./scripts/setup.sh` | |
| 3.1 | Top-level help | `cargo run -p flowpilot -- --help` | |
| 3.2 | Run help | `cargo run -p flowpilot -- run --help` | |
| 3.3 | Status help | `cargo run -p flowpilot -- status --help` | |
| 3.4 | Backtest help | `cargo run -p flowpilot -- backtest --help` | |
| 4.1 | Missing config | `--config nonexistent.toml` | |
| 4.2 | Invalid TOML | `--config config/bad.toml` | |
| 4.3 | Missing .env | Remove `.env`, run default config | |
| 4.4 | grid_count < 2 | `grid_count = 1` | |
| 4.5 | upper < lower | `upper_price = "40000"` | |
| 4.6 | drawdown > 100 | `max_drawdown_pct = "150"` | |
| 4.7 | drawdown = 0 | `max_drawdown_pct = "0"` | |
| 4.8 | Low grid_count warning | `grid_count = 3` | |
| 5.1 | Paper grid startup | `--paper --strategy grid` | |
| 5.2 | Startup banner logs | Check log sequence | |
| 5.3 | Grid Ctrl+C shutdown | Send SIGINT | |
| 6.1 | Arb disabled | `--strategy arb` (arb disabled) | |
| 6.2 | Arb no solana | Arb enabled, no `[solana]` | |
| 7 | Both strategies | `--strategy both` | |
| 8.1 | Status with data | `status --db data/paper.db` | |
| 8.2 | Status default path | `status` | |
| 8.3 | Status missing DB | `status --db nonexistent.db` | |
| 9.1 | Backtest valid CSV | `--prices test_prices.csv` | |
| 9.3 | Backtest empty CSV | `--prices empty.csv` | |
| 9.4 | Backtest bad CSV | `--prices bad.csv` | |
| 9.5 | Backtest missing file | `--prices nonexistent.csv` | |
| 10.4 | Telegram start alert | Check Telegram | |
| 10.5 | Telegram shutdown alert | Check Telegram after Ctrl+C | |
| 11 | Graceful shutdown | Full shutdown log sequence | |
| 12.3 | Systemd start | `systemctl start flowpilot` | |
| 12.4 | Systemd stop | `systemctl stop flowpilot` | |
| 13.1 | RUST_LOG override | `RUST_LOG=debug` | |
| 13.2 | --paper overrides config | Config `mode="live"` + `--paper` | |

---

## Source Files Reference

| File | Purpose |
|---|---|
| `bins/flowpilot/src/cli.rs` | CLI definitions (commands, flags, defaults) |
| `bins/flowpilot/src/main.rs` | Startup banner, status, backtest implementations |
| `bins/flowpilot/src/orchestrator.rs` | Exchange creation, strategy spawning, shutdown |
| `crates/flowpilot-core/src/config.rs` | Config validation rules |
| `config/default.toml` | Default config values |
| `config/paper.toml` | Paper trading config |
| `scripts/setup.sh` | Interactive setup |
| `scripts/flowpilot.service` | Systemd unit file |
| `.env.example` | Environment variable template |
