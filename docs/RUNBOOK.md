# Flowpilot Operational Runbook

This runbook covers day-to-day operations for running flowpilot in production. Written for a solo developer operating without AI assistance.

---

## 1. Pre-flight Checklist

Run through these before every startup (especially when switching from paper to live).

### 1.1 Verify Trading Mode

```bash
grep '^mode' config/default.toml
# Expected: mode = "paper" or mode = "live"
```

For edge strategy specifically, also check `paper_mode`:

```bash
grep 'paper_mode' config/default.toml
# Expected: paper_mode = true (for safe testing)
```

**Both** `mode = "live"` AND `paper_mode = false` are required for real edge trades.

### 1.2 Check Wallet SOL Balance

Your wallet needs SOL for transaction fees. Check via Solana CLI:

```bash
solana balance $(cat ~/.config/solana/id.json | solana-keygen pubkey -)
# Need at least 0.05 SOL for transaction fees
```

Or check the keypair path from your config:

```bash
grep 'keypair_path' config/default.toml
# Verify the file exists and is readable
```

### 1.3 Verify RPC Endpoint

```bash
curl -s -X POST -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"getHealth"}' \
  https://api.mainnet-beta.solana.com
# Expected: {"jsonrpc":"2.0","result":"ok","id":1}
```

If using a paid RPC (Helius, QuickNode), test that endpoint instead:

```bash
grep 'rpc_url' config/default.toml
```

### 1.4 Test Tokensafe Connectivity

```bash
# For local Tokensafe
curl -s "http://localhost:3000/v1/check/lite?mint=JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN" | jq .risk_score

# For hosted Tokensafe
curl -s "https://tokensafe-production.up.railway.app/v1/check/lite?mint=JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN" | jq .risk_score
```

If Tokensafe is down and you still want to run edge, set `tokensafe_enabled = false` in config (tokens will only be checked via Jupiter Shield + audit fields).

### 1.5 Verify Config Loads

```bash
cargo run -p flowpilot -- run --paper --strategy edge 2>&1 | head -20
# Look for "edge strategy initialized" line
# Ctrl+C immediately if just testing config
```

### 1.6 Check .env File

Ensure all required secrets are present in `.env`:

```bash
# Required for Solana strategies
SOLANA_KEYPAIR_PATH=/path/to/keypair.json

# Optional: higher Jupiter rate limits
JUP_API_KEY=your-key-here

# Optional: required for copy trading
HELIUS_API_KEY=your-key-here

# Optional: Telegram notifications
TELEGRAM_BOT_TOKEN=your-bot-token
```

---

## 2. Starting and Stopping

### 2.1 Starting

**Development / testing:**

```bash
# Paper mode, all strategies
cargo run -p flowpilot -- run --paper

# Paper mode, single strategy
cargo run -p flowpilot -- run --paper --strategy edge

# With custom config
cargo run -p flowpilot -- run -c config/edge.toml --strategy edge

# With debug logging
RUST_LOG=debug cargo run -p flowpilot -- run --strategy edge
```

**Production (release binary):**

```bash
# Build once
cargo build --release -p flowpilot

# Run
./target/release/flowpilot run -c config/production.toml --strategy edge
```

**Via systemd (recommended for production):**

```bash
sudo systemctl start flowpilot
sudo systemctl status flowpilot
journalctl -u flowpilot -f   # follow logs
```

### 2.2 Graceful Shutdown

Send SIGTERM or SIGINT (Ctrl+C). The orchestrator will:

1. Broadcast shutdown signal to all strategy tasks
2. Each strategy's `run()` loop exits at the next `shutdown.changed()` check
3. `teardown()` is called with a 30-second timeout per strategy
4. Edge teardown cancels all open trigger orders (live mode only)
5. Alpha/Edge teardown saves position state to JSON files
6. Orchestrator sends Telegram notification (if configured)

```bash
# Graceful
kill -TERM $(pidof flowpilot)
# or
sudo systemctl stop flowpilot
```

### 2.3 Emergency Kill

If the bot is stuck and not responding to SIGTERM:

```bash
kill -9 $(pidof flowpilot)
```

**Warning:** Force-kill skips teardown. For edge strategy in live mode, this means:
- Open trigger orders on Jupiter remain active on-chain
- Positions are saved from the last periodic persist (step 6 of the tick cycle)
- You may need to manually cancel trigger orders via Jupiter

---

## 3. Monitoring

### 3.1 Key Log Lines to Watch

| Log Pattern | Meaning | Severity |
|---|---|---|
| `ENTERED <symbol>` | New position opened | Info |
| `EXITED <symbol>` | Position closed | Info |
| `edge strategy initialized` | Startup successful | Info |
| `alpha strategy initialized` | Startup successful | Info |
| `circuit breaker active` | Portfolio drawdown exceeded threshold; new entries halted | Warning |
| `scanner failed` | Token scanner couldn't fetch data (network issue) | Warning |
| `safety rejected` | Token failed safety gate (expected, happens often) | Info |
| `risk gate rejected` | Risk manager blocked an order | Warning |
| `swap execution failed` | On-chain swap failed (slippage, RPC error) | Error |
| `failed to place graduated exits` | Trigger order placement failed post-buy | Error |
| `CRITICAL: sell-back failed` | Both exit placement and rollback failed; position stuck | Critical |
| `force-sell also failed, position stuck` | Exit retry limit exceeded and force-sell failed | Critical |
| `teardown timed out after 30s` | Strategy didn't clean up in time | Warning |
| `strategy task panicked` | Rust panic in a strategy task | Critical |

### 3.2 Log Level Configuration

Set in `config/default.toml`:

```toml
log_level = "info"   # Options: debug, info, warn, error
```

Override at runtime:

```bash
RUST_LOG=debug ./target/release/flowpilot run ...
RUST_LOG=flowpilot_edge=debug,flowpilot_alpha=info ./target/release/flowpilot run ...
```

### 3.3 Checking Current State

**Position state (edge):**

```bash
cat data/edge/edge_positions.json | jq '.[] | select(.status == "Open") | {symbol, entry_price, current_price, pnl_pct}'
```

**Position state (alpha):**

```bash
cat data/alpha_positions.json | jq '.[] | select(.status == "Open") | {symbol, entry_price, current_price, pnl_pct}'
```

**Trade history:**

```bash
cargo run -p flowpilot -- status --db data/flowpilot.db
cargo run -p flowpilot -- metrics --strategy edge
```

---

## 4. Common Failure Scenarios

### 4.1 Circuit Breaker Trips

**Symptom:** Log shows `circuit breaker active -- skipping new entries`

**What happened:** Portfolio drawdown exceeded `circuit_breaker_pct` (default 25% for edge, configurable in `[risk]` as `max_drawdown_pct` for the global gate).

**Resolution:**
- This is working as designed -- it protects you from cascading losses
- The circuit breaker auto-resets when drawdown recovers
- If you want to override: increase `circuit_breaker_pct` in edge config, or `max_drawdown_pct` in `[risk]`
- Risk manager also has a `circuit_breaker_cooldown_secs` (default 300s = 5 min)
- To force reset: restart the process (risk manager state is in-memory)

### 4.2 RPC Endpoint Down

**Symptom:** Logs full of `solana rpc error`, `failed to get price`, or connection refused

**Resolution:**
1. Check endpoint health (see pre-flight 1.3)
2. Switch to a backup RPC in config:
   ```toml
   [solana]
   rpc_url = "https://your-backup-rpc.example.com"
   ```
3. If using public Solana RPC, you're likely rate-limited. Use a paid provider (Helius, QuickNode, Triton)
4. Restart the bot after changing the config

### 4.3 Jupiter API Errors

**Symptom:** `swap execution failed`, `jupiter shield request failed`, HTTP 429 responses

**Resolution:**
- **Rate limits:** Jupiter free tier is limited. Get an API key at `jup.ag` and set `jupiter_api_key` in config
- **Network errors:** Check if `api.jup.ag` or `lite-api.jup.ag` is reachable
- **Slippage failures:** Increase `max_slippage_bps` (default 300 = 3%). Very volatile tokens may need 500+
- The scanner has a 6-second rate limit between Tokensafe calls (hardcoded in `EdgeSafetyGate`)

### 4.4 Tokensafe Timeouts

**Symptom:** `tokensafe request failed`, `tokensafe parse failed`

**Resolution:**
1. Check if the service is running: `curl -s https://tokensafe-production.up.railway.app/health`
2. If hosting locally: `docker ps` or check the Tokensafe process
3. Temporary workaround: set `tokensafe_enabled = false` in edge config (reduces safety but allows operation)
4. The safety gate has a 10-second HTTP timeout and 30-minute cache TTL (see `crates/flowpilot-edge/src/safety.rs:56-62`)

### 4.5 Position Stuck in NeedsExitPlacement

**Symptom:** Logs show repeated `retry: exit placement still failing` for a position

**Resolution:**
- The system retries exit placement up to 10 times, then force-sells
- If force-sell also fails, position is marked `ExitPlacementRollbackFailed`
- Check the position file: `cat data/edge/edge_positions.json | jq '.[] | select(.status == "NeedsExitPlacement")'`
- Manual resolution: sell the token via Jupiter UI, then manually edit the positions JSON to mark it closed

---

## 5. Recovery Procedures

### 5.1 Restart After Crash

Positions auto-load from JSON files on startup:

- **Edge:** `data/edge/edge_positions.json` (loaded in `EdgeStrategy::initialize()`)
- **Alpha:** `data/alpha_positions.json` (loaded in `AlphaStrategy::initialize()`)

Just restart the process. The strategy will resume monitoring existing positions and scanning for new ones.

```bash
sudo systemctl restart flowpilot
# or
./target/release/flowpilot run -c config/edge.toml --strategy edge
```

### 5.2 Position State Recovery

If the JSON file is corrupted:

```bash
# Check if it parses
cat data/edge/edge_positions.json | jq . > /dev/null 2>&1 && echo "OK" || echo "CORRUPTED"

# If corrupted, restore from backup (if you have one)
cp data/edge/edge_positions.json.bak data/edge/edge_positions.json

# If no backup, check your wallet for remaining token balances
# and reconstruct positions manually or start fresh with an empty array:
echo "[]" > data/edge/edge_positions.json
```

### 5.3 Database Backup and Restore

The SQLite database stores trade history:

```bash
# Backup
cp data/flowpilot.db data/flowpilot.db.backup-$(date +%Y%m%d)

# Restore
cp data/flowpilot.db.backup-20260301 data/flowpilot.db

# Integrity check
sqlite3 data/flowpilot.db "PRAGMA integrity_check;"
```

Set up automated daily backups via cron:

```bash
# Add to crontab -e
0 0 * * * cp /path/to/data/flowpilot.db /path/to/backups/flowpilot.db.$(date +\%Y\%m\%d)
```

---

## 6. Emergency Procedures

### 6.1 Force-Close All Positions

**Option A: Graceful (preferred)**

Send SIGTERM -- the teardown process will:
- Cancel all open trigger orders (edge, live mode)
- Save final position state

```bash
kill -TERM $(pidof flowpilot)
```

**Option B: Disable strategies and restart**

Edit config to disable all strategies:

```toml
[alpha]
enabled = false

[edge]
enabled = false
```

Then restart. The bot starts with no strategies, but positions remain in JSON files.

**Option C: Manual cleanup after force-kill**

If you force-killed the process and have open trigger orders:
1. Go to Jupiter's trigger order interface
2. Cancel any open trigger orders from your wallet
3. Sell remaining tokens manually

### 6.2 Disable Individual Strategies

In your config file, set `enabled = false`:

```toml
[edge]
enabled = false
# or
[alpha]
enabled = false
```

Or use the `--strategy` flag to run only specific strategies:

```bash
./target/release/flowpilot run --strategy alpha  # only alpha, not edge
```

### 6.3 Rotate API Keys

1. Generate new keys from the provider (Jupiter, Helius, Crypto.com)
2. Update `.env` with new values
3. Restart the bot (config reads `.env` on startup via `dotenvy`)
4. Revoke old keys from the provider's dashboard

### 6.4 Switch to Paper Mode Immediately

```bash
# Stop the bot
kill -TERM $(pidof flowpilot)

# Edit config
sed -i 's/^mode = "live"/mode = "paper"/' config/default.toml

# For edge specifically
sed -i 's/^paper_mode = false/paper_mode = true/' config/default.toml

# Restart
sudo systemctl restart flowpilot
```

---

## 7. Useful Commands Quick Reference

```bash
# Run paper mode
cargo run -p flowpilot -- run --paper --strategy edge

# Check trade history
cargo run -p flowpilot -- status

# View performance metrics
cargo run -p flowpilot -- metrics
cargo run -p flowpilot -- metrics --strategy edge

# Export trades
cargo run -p flowpilot -- export -f csv -o trades.csv

# Generate tax report
cargo run -p flowpilot -- tax-report --year 2026 --method fifo -o tax-2026.csv

# View open positions
cat data/edge/edge_positions.json | jq '[.[] | select(.status == "Open")] | length'
cat data/alpha_positions.json | jq '[.[] | select(.status == "Open")] | length'

# Follow logs (systemd)
journalctl -u flowpilot -f

# Check if process is running
pgrep -a flowpilot
```

---

## 8. Configuration Quick Reference

| Config Field | File | Default | What It Does |
|---|---|---|---|
| `mode` | root | `"paper"` | Global trading mode |
| `log_level` | root | `"info"` | Logging verbosity |
| `db_path` | root | `"data/flowpilot.db"` | SQLite trade history |
| `max_drawdown_pct` | `[risk]` | `"10"` | Circuit breaker threshold |
| `daily_loss_limit_usd` | `[risk]` | `"50"` | Daily loss halt |
| `max_open_orders` | `[risk]` | `50` | Order count limit |
| `paper_mode` | `[edge]` | `true` | Edge paper trading toggle |
| `scan_interval_secs` | `[edge]`/`[alpha]` | `300` | Seconds between scan cycles |
| `max_positions` | `[edge]`/`[alpha]` | `4` | Max open positions |
| `total_budget_usd` | `[edge]`/`[alpha]` | `"20.00"` | Capital budget |
| `trailing_stop_pct` | `[edge]`/`[alpha]` | `"15.0"` | Trailing stop from peak |
| `max_position_age_hours` | `[edge]`/`[alpha]` | `48` | Force-close age |
| `circuit_breaker_pct` | `[edge]` | `"25.0"` | Edge-specific drawdown halt |
| `tokensafe_url` | `[edge]`/`[alpha]` | varies | Safety gate API endpoint |
| `rpc_url` | `[solana]` | mainnet beta | Solana RPC endpoint |
| `keypair_path` | `[solana]` | env var | Wallet keypair file |
