# Flowpilot Deployment Guide

Step-by-step guide for deploying flowpilot on a Linux VPS (Ubuntu/Debian).

---

## 1. VPS Requirements

- **OS:** Ubuntu 22.04+ or Debian 12+
- **RAM:** Minimum 4 GB (the Solana SDK requires ~2 GB during compilation)
- **Disk:** 10 GB free (source + build artifacts + data)
- **CPU:** 2+ cores recommended for build speed
- **Network:** Outbound HTTPS access to Solana RPC, Jupiter API, Tokensafe

---

## 2. System Setup

### 2.1 Install System Dependencies

```bash
sudo apt update && sudo apt upgrade -y
sudo apt install -y \
  build-essential \
  pkg-config \
  libssl-dev \
  libudev-dev \
  git \
  sqlite3 \
  jq \
  curl
```

### 2.2 Install Rust Toolchain

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# Verify (need 1.85+ for Edition 2024)
rustc --version
```

### 2.3 Install Solana CLI (Optional, for Wallet Management)

```bash
sh -c "$(curl -sSfL https://release.anza.xyz/stable/install)"

# Add to PATH permanently (add to ~/.bashrc or ~/.zshrc)
echo 'export PATH="$HOME/.local/share/solana/install/active_release/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc

# Configure for mainnet with your flowpilot keypair
solana config set --url https://api.mainnet-beta.solana.com \
  --keypair ~/.config/solana/flowpilot-keypair.json

# Verify
solana --version   # should show 3.x+
solana address     # your flowpilot wallet pubkey
solana balance     # SOL balance
```

---

## 3. Project Setup

### 3.1 Clone and Build

```bash
# Clone
git clone <your-repo-url> ~/flowpilot
cd ~/flowpilot

# Build release binary (this takes 5-15 minutes and ~2 GB RAM)
cargo build --release -p flowpilot

# Verify
./target/release/flowpilot --help
```

If the build runs out of memory (OOM), try limiting parallelism:

```bash
CARGO_BUILD_JOBS=1 cargo build --release -p flowpilot
```

### 3.2 Create Directory Structure

```bash
mkdir -p ~/flowpilot/data/edge
mkdir -p ~/flowpilot/config
mkdir -p ~/flowpilot/backups
```

### 3.3 Configure

Copy and customize the config:

```bash
# Start from the template
cp config/default.toml config/production.toml
```

Edit `config/production.toml` -- key settings to change:

```toml
# Set to "live" ONLY when ready for real trading
mode = "paper"
log_level = "info"
db_path = "data/flowpilot.db"

[risk]
max_drawdown_pct = "10"
daily_loss_limit_usd = "50"

[solana]
rpc_url = "https://your-rpc-provider.example.com"  # Use a paid RPC
ws_url = "wss://your-rpc-provider.example.com"
keypair_path = "/home/flowpilot/.config/solana/id.json"

[edge]
enabled = true
paper_mode = true    # Set false ONLY for live trading
seed_budget_usd = "20.00"
tokensafe_url = "https://tokensafe-production.up.railway.app"
data_dir = "data/edge"
# jupiter_api_key = "${JUP_API_KEY}"
```

### 3.4 Create .env File

```bash
cat > ~/flowpilot/.env << 'EOF'
# Solana wallet keypair (NEVER commit this file)
SOLANA_KEYPAIR_PATH=/home/flowpilot/.config/solana/id.json

# Jupiter API key (optional, for higher rate limits)
# JUP_API_KEY=your-jupiter-api-key

# Helius API key (required for copy trading only)
# HELIUS_API_KEY=your-helius-api-key

# Telegram notifications (optional)
# TELEGRAM_BOT_TOKEN=your-bot-token

# CEX API keys (only if using grid strategy with Crypto.com)
# CEX_API_KEY=your-key
# CEX_SECRET_KEY=your-secret
EOF

chmod 600 ~/flowpilot/.env
```

### 3.5 Set Up Solana Wallet

```bash
# Generate a new keypair (or copy your existing one)
solana-keygen new -o /home/flowpilot/.config/solana/id.json

# Fund it with SOL for transaction fees (at least 0.05 SOL)
# Transfer SOL to the pubkey shown by:
solana-keygen pubkey /home/flowpilot/.config/solana/id.json

# Fund with USDC for trading
# Transfer USDC to the same wallet address
```

---

## 4. Systemd Service

### 4.1 Create Service File

```bash
sudo tee /etc/systemd/system/flowpilot.service << 'EOF'
[Unit]
Description=Flowpilot Trading Bot
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=flowpilot
Group=flowpilot
WorkingDirectory=/home/flowpilot/flowpilot
ExecStart=/home/flowpilot/flowpilot/target/release/flowpilot run -c config/production.toml --strategy edge
Restart=on-failure
RestartSec=30
TimeoutStopSec=60

# Environment
EnvironmentFile=/home/flowpilot/flowpilot/.env

# Security hardening
NoNewPrivileges=true
ProtectSystem=strict
ReadWritePaths=/home/flowpilot/flowpilot/data
ProtectHome=read-only

# Logging
StandardOutput=journal
StandardError=journal
SyslogIdentifier=flowpilot

[Install]
WantedBy=multi-user.target
EOF
```

**Important:** Adjust `User`, `WorkingDirectory`, and `ExecStart` paths to match your setup. If running as your own user instead of a dedicated `flowpilot` user, change `User=` and paths accordingly.

### 4.2 Create Dedicated User (Optional but Recommended)

```bash
sudo useradd -r -m -s /bin/bash flowpilot
sudo cp -r ~/flowpilot /home/flowpilot/flowpilot
sudo chown -R flowpilot:flowpilot /home/flowpilot/flowpilot
```

### 4.3 Enable and Start

```bash
sudo systemctl daemon-reload
sudo systemctl enable flowpilot
sudo systemctl start flowpilot

# Check status
sudo systemctl status flowpilot

# Follow logs
journalctl -u flowpilot -f
```

### 4.4 Common systemctl Commands

```bash
sudo systemctl start flowpilot     # Start
sudo systemctl stop flowpilot      # Graceful stop (SIGTERM)
sudo systemctl restart flowpilot   # Stop + Start
sudo systemctl status flowpilot    # Check running state
sudo systemctl disable flowpilot   # Don't start on boot
```

---

## 5. Database Management

### 5.1 SQLite Database

Trade history is stored in `data/flowpilot.db`. Position state is stored in JSON files:
- `data/edge/edge_positions.json`
- `data/alpha_positions.json`

### 5.2 Automated Backup (Cron)

```bash
# Create backup script
cat > ~/flowpilot/scripts/backup.sh << 'SCRIPT'
#!/bin/bash
BACKUP_DIR="/home/flowpilot/flowpilot/backups"
DATE=$(date +%Y%m%d-%H%M%S)

# Database backup
cp data/flowpilot.db "$BACKUP_DIR/flowpilot.db.$DATE"

# Position state backup
cp data/edge/edge_positions.json "$BACKUP_DIR/edge_positions.json.$DATE" 2>/dev/null
cp data/alpha_positions.json "$BACKUP_DIR/alpha_positions.json.$DATE" 2>/dev/null

# Keep only last 30 days of backups
find "$BACKUP_DIR" -name "*.db.*" -mtime +30 -delete
find "$BACKUP_DIR" -name "*.json.*" -mtime +30 -delete
SCRIPT

chmod +x ~/flowpilot/scripts/backup.sh

# Add to crontab (daily at midnight UTC)
(crontab -l 2>/dev/null; echo "0 0 * * * cd /home/flowpilot/flowpilot && ./scripts/backup.sh") | crontab -
```

### 5.3 Integrity Check

```bash
sqlite3 data/flowpilot.db "PRAGMA integrity_check;"
```

---

## 6. Log Management

### 6.1 Journald (Default)

When running via systemd, logs go to journald:

```bash
# Follow live logs
journalctl -u flowpilot -f

# Last 100 lines
journalctl -u flowpilot -n 100

# Logs from today
journalctl -u flowpilot --since today

# Logs from last hour
journalctl -u flowpilot --since "1 hour ago"

# Search for errors
journalctl -u flowpilot --since today | grep -i error

# Search for entries/exits
journalctl -u flowpilot --since today | grep "ENTERED\|EXITED"
```

### 6.2 Log Rotation

Journald handles rotation automatically. To configure retention:

```bash
sudo tee /etc/systemd/journald.conf.d/flowpilot.conf << 'EOF'
[Journal]
SystemMaxUse=500M
MaxRetentionSec=30day
EOF

sudo systemctl restart systemd-journald
```

### 6.3 File-Based Logging (Alternative)

If you prefer file logging instead of journald, redirect in the service file:

```ini
StandardOutput=append:/home/flowpilot/flowpilot/logs/flowpilot.log
StandardError=append:/home/flowpilot/flowpilot/logs/flowpilot.log
```

Then set up logrotate:

```bash
sudo tee /etc/logrotate.d/flowpilot << 'EOF'
/home/flowpilot/flowpilot/logs/flowpilot.log {
    daily
    rotate 14
    compress
    delaycompress
    missingok
    notifempty
    copytruncate
}
EOF
```

---

## 7. Upgrade Procedure

### 7.1 Standard Upgrade

```bash
# 1. Stop the bot
sudo systemctl stop flowpilot

# 2. Back up everything
cd ~/flowpilot
./scripts/backup.sh

# 3. Keep the old binary
cp target/release/flowpilot target/release/flowpilot.prev

# 4. Pull new code
git pull origin master

# 5. Build new release
cargo build --release -p flowpilot

# 6. Start
sudo systemctl start flowpilot

# 7. Verify
journalctl -u flowpilot -f
# Look for successful initialization messages
```

### 7.2 Rollback

If the new version has problems:

```bash
sudo systemctl stop flowpilot

# Restore previous binary
cp target/release/flowpilot.prev target/release/flowpilot

# Restore database if needed
cp backups/flowpilot.db.YYYYMMDD data/flowpilot.db

# Restore positions if needed
cp backups/edge_positions.json.YYYYMMDD data/edge/edge_positions.json

sudo systemctl start flowpilot
```

### 7.3 Upgrade Checklist

1. Read the CHANGELOG for breaking changes
2. Stop the bot: `sudo systemctl stop flowpilot`
3. Back up: `./scripts/backup.sh`
4. Keep old binary: `cp target/release/flowpilot target/release/flowpilot.prev`
5. Pull: `git pull origin master`
6. Check for config changes: `git diff HEAD~1 config/default.toml`
7. Build: `cargo build --release -p flowpilot`
8. Update config if needed (new fields, renamed fields)
9. Start: `sudo systemctl start flowpilot`
10. Verify logs: `journalctl -u flowpilot -f` -- look for initialization messages
11. Check positions: `cat data/edge/edge_positions.json | jq length`

---

## 8. Health Verification

After deployment or upgrade, verify these:

```bash
# 1. Process is running
pgrep -a flowpilot

# 2. No error spam in logs
journalctl -u flowpilot --since "5 min ago" | grep -c ERROR
# Should be 0 or very low

# 3. Strategy initialized
journalctl -u flowpilot --since "5 min ago" | grep "initialized"

# 4. Scanner is working
journalctl -u flowpilot --since "10 min ago" | grep "Scanned\|scanning"

# 5. Position state is valid JSON
cat data/edge/edge_positions.json | jq . > /dev/null && echo "OK"

# 6. Database is healthy
sqlite3 data/flowpilot.db "PRAGMA integrity_check;"
```

---

## 9. Security Notes

- **Never commit `.env`**, keypair files, or `production.toml` (all in `.gitignore`)
- Use `chmod 600` on `.env` and keypair files
- Use a dedicated user account for the bot
- Keep wallet SOL balance minimal (just enough for fees)
- Start with `paper_mode = true` and small budgets
- Use a paid RPC provider for reliability and to avoid rate limits
- Rotate API keys periodically (see RUNBOOK.md section 6.3)
