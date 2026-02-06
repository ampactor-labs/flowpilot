#!/usr/bin/env bash
set -euo pipefail

# flowpilot interactive setup script
# Run: ./scripts/setup.sh

BOLD='\033[1m'
GREEN='\033[0;32m'
YELLOW='\033[0;33m'
RED='\033[0;31m'
NC='\033[0m'

info()  { echo -e "${GREEN}[+]${NC} $1"; }
warn()  { echo -e "${YELLOW}[!]${NC} $1"; }
error() { echo -e "${RED}[x]${NC} $1"; }
heading() { echo -e "\n${BOLD}$1${NC}"; }

PROJECT_DIR="$(cd "$(dirname "$0")/.." && pwd)"

heading "flowpilot setup"
echo "This script will configure your environment and build the project."
echo ""

# --- Check Rust toolchain ---
heading "Checking prerequisites..."

if ! command -v cargo &>/dev/null; then
    error "Rust toolchain not found."
    echo "  Install Rust: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    exit 1
fi

RUST_VERSION=$(rustc --version)
info "Found: $RUST_VERSION"

# --- Set up .env ---
heading "Environment configuration"

ENV_FILE="$PROJECT_DIR/.env"

if [ -f "$ENV_FILE" ]; then
    warn ".env already exists. Skipping creation."
    echo "  Edit $ENV_FILE manually if you need to change credentials."
else
    cp "$PROJECT_DIR/.env.example" "$ENV_FILE"
    info "Created .env from .env.example"

    echo ""
    echo "  You need a Crypto.com Exchange API key."
    echo "  Create one at: https://crypto.com/exchange -> Settings -> API Keys"
    echo "  Disable withdrawal permissions for safety."
    echo ""

    read -rp "  Enter your CEX API key (or press Enter to skip): " CEX_KEY
    if [ -n "$CEX_KEY" ]; then
        sed -i "s|CEX_API_KEY=.*|CEX_API_KEY=$CEX_KEY|" "$ENV_FILE"
        info "API key saved."
    else
        warn "Skipped. Edit .env later before running the bot."
    fi

    read -rsp "  Enter your CEX secret key (or press Enter to skip): " CEX_SECRET
    echo ""
    if [ -n "$CEX_SECRET" ]; then
        sed -i "s|CEX_SECRET_KEY=.*|CEX_SECRET_KEY=$CEX_SECRET|" "$ENV_FILE"
        info "Secret key saved."
    else
        warn "Skipped."
    fi

    # --- Telegram (optional) ---
    echo ""
    read -rp "  Set up Telegram notifications? [y/N]: " SETUP_TELEGRAM
    if [[ "$SETUP_TELEGRAM" =~ ^[Yy]$ ]]; then
        read -rp "  Telegram bot token: " TG_TOKEN
        if [ -n "$TG_TOKEN" ]; then
            sed -i "s|TELEGRAM_BOT_TOKEN=.*|TELEGRAM_BOT_TOKEN=$TG_TOKEN|" "$ENV_FILE"
            info "Bot token saved."
        fi

        read -rp "  Telegram chat ID: " TG_CHAT
        if [ -n "$TG_CHAT" ]; then
            sed -i "s|TELEGRAM_CHAT_ID=.*|TELEGRAM_CHAT_ID=$TG_CHAT|" "$ENV_FILE"
            info "Chat ID saved."
        fi

        echo ""
        echo "  Remember to uncomment the [telegram] section in config/default.toml"
        echo "  and set chat_id to $TG_CHAT there as well."
    fi
fi

# --- Build ---
heading "Building project..."

cd "$PROJECT_DIR"

info "Running: cargo build --release"
if cargo build --release; then
    info "Build succeeded."
else
    error "Build failed. Check the errors above."
    exit 1
fi

# --- Tests ---
heading "Running tests..."

if cargo test --workspace; then
    info "All tests passed."
else
    warn "Some tests failed. Review the output above."
fi

# --- Done ---
heading "Setup complete"
echo ""
echo "  Next steps:"
echo ""
echo "  1. Review config/default.toml and adjust grid parameters for"
echo "     current market conditions (price range, grid count, investment)."
echo ""
echo "  2. Start with paper trading:"
echo "     cargo run -p flowpilot -- run --paper"
echo ""
echo "  3. Watch the logs for a few hours. Check that grid orders are"
echo "     being placed and filled as expected."
echo ""
echo "  4. When ready, switch to live mode by changing mode = \"live\""
echo "     in config/default.toml or removing the --paper flag."
echo ""
echo "  5. For 24/7 operation, install the systemd service:"
echo "     sudo cp scripts/flowpilot.service /etc/systemd/system/"
echo "     sudo systemctl enable --now flowpilot"
echo ""
echo "  See README.md for full documentation."
echo ""
