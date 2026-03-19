//! Position tracking and P&L management.
//!
//! Tracks open trading positions with entry/exit logic:
//! - Trailing stop-loss: exit when price drops X% from peak
//! - Take-profit: exit when P&L reaches target %
//! - Age limit: force-close positions held too long
//!
//! Persists to JSON file for crash recovery.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::path::Path;

use crate::config::AlphaConfig;
use crate::types::{Position, PositionStatus};

/// Manages the lifecycle of trading positions.
pub struct PositionManager {
    positions: Vec<Position>,
    config: AlphaConfig,
}

impl PositionManager {
    /// Create a new position manager.
    pub fn new(config: AlphaConfig) -> Self {
        Self {
            positions: Vec::new(),
            config,
        }
    }

    /// Open a new position and track it.
    pub fn open_position(
        &mut self,
        mint: String,
        symbol: String,
        entry_price: Decimal,
        amount_usd: Decimal,
        token_amount: Decimal,
        token_decimals: u8,
    ) -> Position {
        let position = Position {
            id: uuid::Uuid::new_v4().to_string(),
            mint,
            symbol,
            entry_price,
            entry_amount_usd: amount_usd,
            token_amount,
            token_decimals,
            current_price: entry_price,
            highest_price: entry_price,
            pnl_pct: dec!(0),
            trailing_stop_pct: self.config.trailing_stop_pct,
            take_profit_pct: self.config.take_profit_pct,
            opened_at: chrono::Utc::now().timestamp(),
            status: PositionStatus::Open,
        };
        self.positions.push(position.clone());
        position
    }

    /// Update the current price for a position identified by mint.
    pub fn update_price(&mut self, mint: &str, current_price: Decimal) {
        if let Some(pos) = self
            .positions
            .iter_mut()
            .find(|p| p.mint == mint && p.status == PositionStatus::Open)
        {
            pos.current_price = current_price;
            if current_price > pos.highest_price {
                pos.highest_price = current_price;
            }
            pos.pnl_pct = (current_price - pos.entry_price) / pos.entry_price * dec!(100);
        }
    }

    /// Check all open positions for exit conditions.
    /// Returns positions that should be closed along with the exit reason.
    pub fn check_exits(&self) -> Vec<(Position, PositionStatus)> {
        let now = chrono::Utc::now().timestamp();
        let mut exits = Vec::new();

        for pos in &self.positions {
            if pos.status != PositionStatus::Open {
                continue;
            }

            // Trailing stop: price fell too far from peak
            let trailing_threshold =
                pos.highest_price * (Decimal::ONE - pos.trailing_stop_pct / dec!(100));
            if pos.current_price < trailing_threshold {
                exits.push((pos.clone(), PositionStatus::TrailingStopHit));
                continue;
            }

            // Take profit: P&L reached target
            if pos.pnl_pct >= pos.take_profit_pct {
                exits.push((pos.clone(), PositionStatus::TakeProfitHit));
                continue;
            }

            // Age expired: held too long
            let max_age_secs = (self.config.max_position_age_hours * 3600) as i64;
            if now - pos.opened_at > max_age_secs {
                exits.push((pos.clone(), PositionStatus::AgeExpired));
            }
        }

        exits
    }

    /// Close a position by setting its status.
    pub fn close_position(&mut self, id: &str, status: PositionStatus) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.status = status;
        }
    }

    /// Get all currently open positions.
    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|p| p.status == PositionStatus::Open)
            .collect()
    }

    /// Calculate remaining budget available for new positions.
    pub fn available_budget(&self) -> Decimal {
        let used: Decimal = self
            .open_positions()
            .iter()
            .map(|p| p.entry_amount_usd)
            .sum();
        self.config.seed_budget_usd - used
    }

    /// Persist positions to a JSON file on disk.
    pub fn save(&self, data_dir: &str) -> anyhow::Result<()> {
        let dir = Path::new(data_dir);
        std::fs::create_dir_all(dir)?;
        let path = dir.join("alpha_positions.json");
        let json = serde_json::to_string_pretty(&self.positions)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    /// Load positions from a JSON file on disk.
    pub fn load(&mut self, data_dir: &str) -> anyhow::Result<()> {
        let path = Path::new(data_dir).join("alpha_positions.json");
        if path.exists() {
            let data = std::fs::read_to_string(&path)?;
            self.positions = serde_json::from_str(&data)?;
            tracing::info!(
                "Loaded {} positions from {}",
                self.positions.len(),
                path.display()
            );
        } else {
            tracing::info!(
                "No existing positions file at {}, starting fresh",
                path.display()
            );
        }
        Ok(())
    }

    /// Get a summary of all positions: (total_pnl, open_count, closed_count, win_rate).
    pub fn summary(&self) -> (Decimal, usize, usize, f64) {
        let total_pnl: Decimal = self
            .positions
            .iter()
            .map(|p| (p.current_price - p.entry_price) * p.token_amount)
            .sum();

        let open_count = self
            .positions
            .iter()
            .filter(|p| p.status == PositionStatus::Open)
            .count();

        let closed: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| p.status != PositionStatus::Open)
            .collect();

        let closed_count = closed.len();

        let win_rate = if closed_count > 0 {
            let winners = closed
                .iter()
                .filter(|p| p.current_price > p.entry_price)
                .count();
            winners as f64 / closed_count as f64
        } else {
            0.0
        };

        (total_pnl, open_count, closed_count, win_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    /// Build a minimal `AlphaConfig` suitable for unit tests.
    fn test_config() -> AlphaConfig {
        AlphaConfig {
            enabled: true,
            scan_interval_secs: 300,
            max_positions: 4,
            position_size_usd: dec!(5.00),
            seed_budget_usd: dec!(20.00),
            min_liquidity_usd: dec!(10_000),
            min_volume_24h: dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15),
            take_profit_pct: dec!(100),
            max_position_age_hours: 48,
            tokensafe_url: "http://localhost:3000".into(),
            jupiter_api_key: None,
            data_dir: "data".into(),
            tokensafe_enabled: true,
        }
    }

    fn open_one_position(mgr: &mut PositionManager) -> Position {
        mgr.open_position(
            "MINT_A".to_string(),
            "AAA".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        )
    }

    // ── open_position ──────────────────────────────────────────────────────

    #[test]
    fn open_position_initial_state() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        assert_eq!(pos.status, PositionStatus::Open);
        assert_eq!(pos.pnl_pct, dec!(0));
        assert_eq!(pos.highest_price, pos.entry_price);
        assert_eq!(pos.current_price, pos.entry_price);
    }

    // ── update_price ───────────────────────────────────────────────────────

    #[test]
    fn update_price_tracks_pnl_and_watermark() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        // Price goes up 50 %
        mgr.update_price(&pos.mint, dec!(1.50));
        let updated = mgr.open_positions();
        let p = updated[0];

        assert_eq!(p.current_price, dec!(1.50));
        assert_eq!(p.highest_price, dec!(1.50));
        // pnl_pct = (1.50 - 1.00) / 1.00 * 100 = 50
        assert_eq!(p.pnl_pct, dec!(50));
    }

    #[test]
    fn update_price_no_lower_high_on_pullback() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        // Pump to peak
        mgr.update_price(&pos.mint, dec!(2.00));
        // Pull back
        mgr.update_price(&pos.mint, dec!(1.60));

        let updated = mgr.open_positions();
        let p = updated[0];
        assert_eq!(
            p.highest_price,
            dec!(2.00),
            "highest_price must not decrease"
        );
        assert_eq!(p.current_price, dec!(1.60));
    }

    // ── check_exits — trailing stop ────────────────────────────────────────

    #[test]
    fn trailing_stop_triggers() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        // Peak at 2.00
        mgr.update_price(&pos.mint, dec!(2.00));

        // Price drops 20% from peak: 2.00 * (1 - 0.20) = 1.60
        // trailing_stop_pct = 15, threshold = 2.00 * 0.85 = 1.70
        // 1.60 < 1.70 => should trigger
        mgr.update_price(&pos.mint, dec!(1.60));

        let exits = mgr.check_exits();
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].1, PositionStatus::TrailingStopHit);
    }

    #[test]
    fn trailing_stop_no_trigger_above_threshold() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        // Peak at 2.00
        mgr.update_price(&pos.mint, dec!(2.00));

        // Price drops to 1.75 — still above threshold (2.00 * 0.85 = 1.70)
        mgr.update_price(&pos.mint, dec!(1.75));

        let exits = mgr.check_exits();
        assert!(
            exits.is_empty(),
            "trailing stop should not trigger above threshold"
        );
    }

    // ── check_exits — take profit ─────────────────────────────────────────

    #[test]
    fn take_profit_triggers() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        // Exactly 100 % gain
        mgr.update_price(&pos.mint, dec!(2.00));

        let exits = mgr.check_exits();
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].1, PositionStatus::TakeProfitHit);
    }

    // ── check_exits — age expired ──────────────────────────────────────────

    #[test]
    fn age_expired_triggers() {
        // Use a 1-hour max age. We'll backdated opened_at by 2 hours via
        // JSON persistence, which is the only way to inject an old timestamp
        // without exposing private internals.
        let config = AlphaConfig {
            max_position_age_hours: 1,
            ..test_config()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_str().expect("utf8 path").to_string();

        // Open a position, then persist it.
        let mut mgr = PositionManager::new(config.clone());
        open_one_position(&mut mgr);
        mgr.save(&data_dir).expect("save failed");

        // Manually backdate opened_at by 7200 seconds (2 hours) in the JSON.
        let path = dir.path().join("alpha_positions.json");
        let json = std::fs::read_to_string(&path).expect("read json");
        let now = chrono::Utc::now().timestamp();
        let two_hours_ago = now - 7200;
        // Replace the "opened_at": <timestamp> field in the JSON.
        let json = {
            let mut positions: Vec<serde_json::Value> =
                serde_json::from_str(&json).expect("parse json");
            for p in &mut positions {
                p["opened_at"] = serde_json::Value::Number(two_hours_ago.into());
            }
            serde_json::to_string_pretty(&positions).expect("re-serialize")
        };
        std::fs::write(&path, json).expect("write backdated json");

        // Reload into a fresh manager and verify age expiry triggers.
        let mut mgr2 = PositionManager::new(config);
        mgr2.load(&data_dir).expect("load failed");

        let exits = mgr2.check_exits();
        assert_eq!(exits.len(), 1, "expected exactly one age-expired exit");
        assert_eq!(exits[0].1, PositionStatus::AgeExpired);
    }

    // ── available_budget ──────────────────────────────────────────────────

    #[test]
    fn available_budget_decreases() {
        let mut mgr = PositionManager::new(test_config());
        let initial = mgr.available_budget();
        assert_eq!(initial, dec!(20.00));

        // Open a $5 position
        open_one_position(&mut mgr);
        assert_eq!(mgr.available_budget(), dec!(15.00));

        // Open another $5 position with a different mint
        mgr.open_position(
            "MINT_B".to_string(),
            "BBB".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        );
        assert_eq!(mgr.available_budget(), dec!(10.00));
    }

    // ── close_position ────────────────────────────────────────────────────

    #[test]
    fn close_position_changes_status() {
        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        assert_eq!(mgr.open_positions().len(), 1);

        mgr.close_position(&pos.id, PositionStatus::ManualClose);

        assert_eq!(
            mgr.open_positions().len(),
            0,
            "closed position must not appear in open_positions()"
        );
    }

    // ── save / load round-trip ─────────────────────────────────────────────

    #[test]
    fn save_load_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_str().expect("utf8 path").to_string();

        let mut mgr = PositionManager::new(test_config());
        let pos = open_one_position(&mut mgr);

        mgr.save(&data_dir).expect("save failed");

        // Load into a fresh manager
        let mut mgr2 = PositionManager::new(test_config());
        mgr2.load(&data_dir).expect("load failed");

        let loaded = mgr2.open_positions();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, pos.id);
        assert_eq!(loaded[0].mint, pos.mint);
        assert_eq!(loaded[0].entry_price, pos.entry_price);
        assert_eq!(loaded[0].entry_amount_usd, pos.entry_amount_usd);
        assert_eq!(loaded[0].status, PositionStatus::Open);
    }

    // ── summary ──────────────────────────────────────────────────────────

    #[test]
    fn summary_calculates_win_rate() {
        let mut mgr = PositionManager::new(test_config());

        // Open two positions at $1.00
        let p1 = mgr.open_position(
            "MINT_WIN".to_string(),
            "WIN".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        );
        let p2 = mgr.open_position(
            "MINT_LOSE".to_string(),
            "LOSE".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        );

        // Winner: price went up
        mgr.update_price(&p1.mint, dec!(1.50));
        mgr.close_position(&p1.id, PositionStatus::TakeProfitHit);

        // Loser: price went down
        mgr.update_price(&p2.mint, dec!(0.80));
        mgr.close_position(&p2.id, PositionStatus::TrailingStopHit);

        let (_pnl, open_count, closed_count, win_rate) = mgr.summary();
        assert_eq!(open_count, 0);
        assert_eq!(closed_count, 2);
        // 1 winner out of 2 closed = 0.5
        assert!(
            (win_rate - 0.5_f64).abs() < f64::EPSILON,
            "expected win_rate 0.5, got {win_rate}"
        );
    }
}
