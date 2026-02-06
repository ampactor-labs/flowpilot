//! Trade data export functionality.
//!
//! Supports exporting trades to CSV (Form 8949 compatible) and JSON formats.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::io::Write;
use thiserror::Error;

use flowpilot_core::types::{OrderSide, Trade};

use crate::tax::{Disposal, TaxReport};

/// Errors that can occur during export.
#[derive(Debug, Error)]
pub enum ExportError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(String),
}

/// Output format for exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    /// Comma-separated values.
    Csv,
    /// JSON format.
    Json,
    /// JSON with pretty printing.
    JsonPretty,
}

/// A trade row formatted for CSV export.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeExportRow {
    /// Trade ID.
    pub id: String,
    /// Order ID.
    pub order_id: String,
    /// Timestamp (ISO 8601).
    pub timestamp: String,
    /// Trading pair (e.g., "SOL/USDT").
    pub pair: String,
    /// Side ("buy" or "sell").
    pub side: String,
    /// Execution price.
    pub price: String,
    /// Quantity traded.
    pub quantity: String,
    /// Total notional (price * quantity).
    pub notional: String,
    /// Fee amount.
    pub fee: String,
    /// Fee asset.
    pub fee_asset: String,
    /// Strategy that generated the trade.
    pub strategy: String,
}

impl From<&Trade> for TradeExportRow {
    fn from(trade: &Trade) -> Self {
        Self {
            id: trade.id.clone(),
            order_id: trade.order_id.clone(),
            timestamp: trade.timestamp.to_rfc3339(),
            pair: trade.pair.to_string(),
            side: match trade.side {
                OrderSide::Buy => "buy".to_string(),
                OrderSide::Sell => "sell".to_string(),
            },
            price: trade.price.to_string(),
            quantity: trade.quantity.to_string(),
            notional: trade.notional().to_string(),
            fee: trade.fee.to_string(),
            fee_asset: trade.fee_asset.clone(),
            strategy: trade.strategy.clone(),
        }
    }
}

/// Form 8949 compatible row for tax reporting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Form8949Row {
    /// Description of property (e.g., "5.0 SOL").
    pub description: String,
    /// Date acquired (MM/DD/YYYY).
    pub date_acquired: String,
    /// Date sold (MM/DD/YYYY).
    pub date_sold: String,
    /// Proceeds (sales price).
    pub proceeds: String,
    /// Cost basis.
    pub cost_basis: String,
    /// Adjustment code (if any).
    pub adjustment_code: String,
    /// Adjustment amount.
    pub adjustment_amount: String,
    /// Gain or loss.
    pub gain_or_loss: String,
    /// Short-term (ST) or long-term (LT).
    pub term: String,
}

impl From<&Disposal> for Form8949Row {
    fn from(disposal: &Disposal) -> Self {
        // Find the earliest acquisition date from lot matches
        let earliest_acquired = disposal
            .lot_matches
            .iter()
            .map(|m| m.holding_days)
            .max()
            .map(|days| disposal.disposed_at - chrono::Duration::days(days))
            .unwrap_or(disposal.disposed_at);

        let total_cost: Decimal = disposal.lot_matches.iter().map(|m| m.cost_basis).sum();

        Self {
            description: format!("{} {}", disposal.quantity, disposal.asset),
            date_acquired: earliest_acquired.format("%m/%d/%Y").to_string(),
            date_sold: disposal.disposed_at.format("%m/%d/%Y").to_string(),
            proceeds: disposal.total_proceeds.to_string(),
            cost_basis: total_cost.to_string(),
            adjustment_code: String::new(),
            adjustment_amount: String::new(),
            gain_or_loss: disposal.realized_gain.to_string(),
            term: if disposal.short_term { "ST" } else { "LT" }.to_string(),
        }
    }
}

/// Exporter for trade and tax data.
pub struct TradeExporter;

impl TradeExporter {
    /// Export trades to CSV format.
    pub fn export_trades_csv<W: Write>(
        trades: &[Trade],
        writer: &mut W,
    ) -> Result<(), ExportError> {
        // Write header
        writeln!(
            writer,
            "id,order_id,timestamp,pair,side,price,quantity,notional,fee,fee_asset,strategy"
        )?;

        // Write rows
        for trade in trades {
            let row = TradeExportRow::from(trade);
            writeln!(
                writer,
                "{},{},{},{},{},{},{},{},{},{},{}",
                escape_csv(&row.id),
                escape_csv(&row.order_id),
                escape_csv(&row.timestamp),
                escape_csv(&row.pair),
                escape_csv(&row.side),
                escape_csv(&row.price),
                escape_csv(&row.quantity),
                escape_csv(&row.notional),
                escape_csv(&row.fee),
                escape_csv(&row.fee_asset),
                escape_csv(&row.strategy),
            )?;
        }

        Ok(())
    }

    /// Export trades to JSON format.
    pub fn export_trades_json<W: Write>(
        trades: &[Trade],
        writer: &mut W,
        pretty: bool,
    ) -> Result<(), ExportError> {
        let rows: Vec<TradeExportRow> = trades.iter().map(TradeExportRow::from).collect();

        let json = if pretty {
            serde_json::to_string_pretty(&rows)
        } else {
            serde_json::to_string(&rows)
        }
        .map_err(|e| ExportError::Serialization(e.to_string()))?;

        writer.write_all(json.as_bytes())?;
        Ok(())
    }

    /// Export trades to the specified format.
    pub fn export_trades<W: Write>(
        trades: &[Trade],
        writer: &mut W,
        format: ExportFormat,
    ) -> Result<(), ExportError> {
        match format {
            ExportFormat::Csv => Self::export_trades_csv(trades, writer),
            ExportFormat::Json => Self::export_trades_json(trades, writer, false),
            ExportFormat::JsonPretty => Self::export_trades_json(trades, writer, true),
        }
    }

    /// Export tax report to Form 8949 compatible CSV.
    pub fn export_form_8949<W: Write>(
        report: &TaxReport,
        writer: &mut W,
    ) -> Result<(), ExportError> {
        // Write header
        writeln!(
            writer,
            "Description of Property,Date Acquired,Date Sold,Proceeds,Cost Basis,Adjustment Code,Adjustment Amount,Gain or Loss,Term"
        )?;

        // Write short-term disposals first
        for disposal in report.disposals.iter().filter(|d| d.short_term) {
            let row = Form8949Row::from(disposal);
            writeln!(
                writer,
                "{},{},{},{},{},{},{},{},{}",
                escape_csv(&row.description),
                escape_csv(&row.date_acquired),
                escape_csv(&row.date_sold),
                escape_csv(&row.proceeds),
                escape_csv(&row.cost_basis),
                escape_csv(&row.adjustment_code),
                escape_csv(&row.adjustment_amount),
                escape_csv(&row.gain_or_loss),
                escape_csv(&row.term),
            )?;
        }

        // Then long-term disposals
        for disposal in report.disposals.iter().filter(|d| !d.short_term) {
            let row = Form8949Row::from(disposal);
            writeln!(
                writer,
                "{},{},{},{},{},{},{},{},{}",
                escape_csv(&row.description),
                escape_csv(&row.date_acquired),
                escape_csv(&row.date_sold),
                escape_csv(&row.proceeds),
                escape_csv(&row.cost_basis),
                escape_csv(&row.adjustment_code),
                escape_csv(&row.adjustment_amount),
                escape_csv(&row.gain_or_loss),
                escape_csv(&row.term),
            )?;
        }

        Ok(())
    }

    /// Export tax report summary to JSON.
    pub fn export_tax_report_json<W: Write>(
        report: &TaxReport,
        writer: &mut W,
        pretty: bool,
    ) -> Result<(), ExportError> {
        let json = if pretty {
            serde_json::to_string_pretty(report)
        } else {
            serde_json::to_string(report)
        }
        .map_err(|e| ExportError::Serialization(e.to_string()))?;

        writer.write_all(json.as_bytes())?;
        Ok(())
    }

    /// Export trades to a file.
    pub fn export_trades_to_file(
        trades: &[Trade],
        path: &str,
        format: ExportFormat,
    ) -> Result<(), ExportError> {
        let mut file = std::fs::File::create(path)?;
        Self::export_trades(trades, &mut file, format)
    }

    /// Export Form 8949 to a file.
    pub fn export_form_8949_to_file(report: &TaxReport, path: &str) -> Result<(), ExportError> {
        let mut file = std::fs::File::create(path)?;
        Self::export_form_8949(report, &mut file)
    }
}

/// Escape a string for CSV output.
fn escape_csv(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tax::{TaxCalculator, TaxMethod};
    use chrono::{Datelike, Utc};
    use flowpilot_core::types::TradePair;
    use rust_decimal_macros::dec;

    fn make_trade(id: &str) -> Trade {
        Trade {
            id: id.into(),
            order_id: "o1".into(),
            pair: TradePair::new("SOL", "USDT"),
            side: OrderSide::Buy,
            price: dec!(100),
            quantity: dec!(10),
            fee: dec!(0.5),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "grid".into(),
        }
    }

    #[test]
    fn test_export_trades_csv() {
        let trades = vec![make_trade("t1"), make_trade("t2")];
        let mut output = Vec::new();

        TradeExporter::export_trades_csv(&trades, &mut output).unwrap();

        let csv = String::from_utf8(output).unwrap();
        assert!(csv.contains("id,order_id,timestamp"));
        assert!(csv.contains("t1"));
        assert!(csv.contains("t2"));
        assert!(csv.contains("SOL/USDT"));
    }

    #[test]
    fn test_export_trades_json() {
        let trades = vec![make_trade("t1")];
        let mut output = Vec::new();

        TradeExporter::export_trades_json(&trades, &mut output, false).unwrap();

        let json = String::from_utf8(output).unwrap();
        let parsed: Vec<TradeExportRow> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "t1");
    }

    #[test]
    fn test_export_trades_json_pretty() {
        let trades = vec![make_trade("t1")];
        let mut output = Vec::new();

        TradeExporter::export_trades_json(&trades, &mut output, true).unwrap();

        let json = String::from_utf8(output).unwrap();
        assert!(json.contains('\n')); // Pretty print has newlines
    }

    #[test]
    fn test_escape_csv() {
        assert_eq!(escape_csv("simple"), "simple");
        assert_eq!(escape_csv("with,comma"), "\"with,comma\"");
        assert_eq!(escape_csv("with\"quote"), "\"with\"\"quote\"");
        assert_eq!(escape_csv("with\nnewline"), "\"with\nnewline\"");
    }

    #[test]
    fn test_form_8949_export() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(0),
            Utc::now(),
            "trade",
            None,
        );

        calc.record_disposal("SOL", dec!(5), dec!(150), dec!(0), Utc::now(), None)
            .unwrap();

        let report = calc.generate_tax_report(Utc::now().date_naive().year());

        let mut output = Vec::new();
        TradeExporter::export_form_8949(&report, &mut output).unwrap();

        let csv = String::from_utf8(output).unwrap();
        assert!(csv.contains("Description of Property"));
        assert!(csv.contains("5 SOL"));
        assert!(csv.contains("ST")); // Short-term
    }

    #[test]
    fn test_tax_report_json_export() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(0),
            Utc::now(),
            "trade",
            None,
        );

        calc.record_disposal("SOL", dec!(5), dec!(150), dec!(0), Utc::now(), None)
            .unwrap();

        let report = calc.generate_tax_report(Utc::now().date_naive().year());

        let mut output = Vec::new();
        TradeExporter::export_tax_report_json(&report, &mut output, false).unwrap();

        let json = String::from_utf8(output).unwrap();
        let parsed: TaxReport = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.disposals.len(), 1);
    }

    #[test]
    fn test_export_format() {
        let trades = vec![make_trade("t1")];

        let mut csv_output = Vec::new();
        TradeExporter::export_trades(&trades, &mut csv_output, ExportFormat::Csv).unwrap();
        assert!(
            String::from_utf8(csv_output)
                .unwrap()
                .contains("id,order_id")
        );

        let mut json_output = Vec::new();
        TradeExporter::export_trades(&trades, &mut json_output, ExportFormat::Json).unwrap();
        assert!(String::from_utf8(json_output).unwrap().starts_with('['));
    }
}
