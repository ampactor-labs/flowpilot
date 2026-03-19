//! JSON persistence for edge positions.
//!
//! Implements save/load with atomic write (tmp → rename), 30-day pruning of closed
//! positions, and crash recovery from an interrupted save (`.tmp` file detection).

use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::path::Path;
use tracing::{debug, info, warn};

use crate::types::Position;

use super::{EdgePositionManager, PositionFileData};

impl EdgePositionManager {
    /// Persist positions to JSON file with 30-day pruning.
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = Path::new(&self.config.data_dir);
        std::fs::create_dir_all(dir)?;
        let path = dir.join("edge_positions.json");

        // Prune: keep open positions + closed within last 30 days
        let cutoff = Utc::now() - Duration::days(30);
        let cutoff_ts = cutoff.timestamp();

        // Accumulate P&L from positions about to be pruned
        let mut pnl_from_pruned = self.cumulative_realized_pnl;
        let to_persist: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| {
                if self.is_open(&p.status) {
                    return true; // always keep open
                }
                // Never prune stranded positions — tokens still on-chain
                if p.stranded_tokens {
                    return true;
                }
                // Closed: keep if within 30 days, otherwise accumulate P&L
                if p.opened_at > cutoff_ts {
                    true
                } else {
                    // About to be pruned — accumulate its P&L only if not already done
                    if !p.pnl_accumulated {
                        let exit_value: Decimal =
                            p.partial_exits.iter().map(|e| e.usd_received).sum();
                        pnl_from_pruned += exit_value - p.entry_amount_usd;
                    }
                    false
                }
            })
            .collect();

        // Filter recently_closed to entries within last 30 minutes
        let now = chrono::Utc::now().timestamp();
        let recent: HashMap<String, i64> = self
            .recently_closed
            .iter()
            .filter(|(_, ts)| now - **ts < 1800)
            .map(|(k, v)| (k.clone(), *v))
            .collect();

        let file_data = PositionFileData {
            cumulative_realized_pnl: pnl_from_pruned,
            positions: to_persist.into_iter().cloned().collect(),
            recently_closed: recent,
        };
        let json = serde_json::to_string_pretty(&file_data)?;
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, &json)?;
        std::fs::rename(&tmp_path, &path)?;
        debug!(
            path = %path.display(),
            count = file_data.positions.len(),
            cumulative_pnl = %pnl_from_pruned,
            "positions saved"
        );
        Ok(())
    }

    /// Load positions from JSON file. Supports both new format (PositionFileData)
    /// and legacy format (bare `Vec<Position>`).
    pub fn load(&mut self) -> anyhow::Result<()> {
        let path = Path::new(&self.config.data_dir).join("edge_positions.json");
        let tmp_path = path.with_extension("json.tmp");

        // Crash recovery: if a .tmp file exists, the previous save was interrupted.
        // Only trust .tmp if it's valid JSON (crash during write = partial file).
        if tmp_path.exists() {
            let tmp_data = std::fs::read_to_string(&tmp_path).unwrap_or_default();
            let tmp_valid = serde_json::from_str::<PositionFileData>(&tmp_data).is_ok()
                || serde_json::from_str::<Vec<Position>>(&tmp_data).is_ok();

            if tmp_valid {
                std::fs::rename(&tmp_path, &path)?;
                warn!("recovered state from interrupted save (.tmp file)");
            } else {
                warn!("corrupt .tmp state file found, discarding");
                let _ = std::fs::remove_file(&tmp_path);
            }
        }

        if path.exists() {
            let data = std::fs::read_to_string(&path)?;
            // Try new format first, fall back to legacy bare array
            if let Ok(file_data) = serde_json::from_str::<PositionFileData>(&data) {
                self.positions = file_data.positions;
                self.cumulative_realized_pnl = file_data.cumulative_realized_pnl;
                self.recently_closed = file_data.recently_closed;
                // Prune entries older than 30 minutes on load
                let now = Utc::now().timestamp();
                self.recently_closed.retain(|_, ts| now - *ts < 1800);
            } else {
                self.positions = serde_json::from_str(&data)?;
                self.cumulative_realized_pnl = Decimal::ZERO;
            }
            info!(
                count = self.positions.len(),
                cumulative_pnl = %self.cumulative_realized_pnl,
                path = %path.display(),
                "positions loaded"
            );
        } else {
            info!(path = %path.display(), "no positions file, starting fresh");
        }
        Ok(())
    }
}
