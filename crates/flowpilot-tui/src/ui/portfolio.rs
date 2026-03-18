//! Portfolio bar widget — mode, budget, invested, available, PnL, drawdown, SOL.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use flowpilot_edge::types::TuiState;

/// GitHub Dark Colorblind palette — blue for positive, orange for negative.
const COLOR_POSITIVE: Color = Color::Rgb(88, 166, 255); // blue
const COLOR_NEGATIVE: Color = Color::Rgb(219, 109, 40); // orange
const COLOR_WARNING: Color = Color::Yellow;
const COLOR_MODE_PAPER: Color = Color::Cyan;
const COLOR_MODE_LIVE: Color = Color::Rgb(219, 109, 40); // orange for caution

/// Render the portfolio summary bar.
pub fn render(f: &mut Frame, area: Rect, state: &TuiState) {
    let mode_color = if state.mode == "LIVE" {
        COLOR_MODE_LIVE
    } else {
        COLOR_MODE_PAPER
    };

    let pnl_color = if state.realized_pnl >= rust_decimal::Decimal::ZERO {
        COLOR_POSITIVE
    } else {
        COLOR_NEGATIVE
    };

    let dd_color = if state.drawdown_pct > 10.0 {
        COLOR_NEGATIVE
    } else if state.drawdown_pct > 5.0 {
        COLOR_WARNING
    } else {
        Color::White
    };

    let uptime_str = format_uptime(state.uptime_secs);

    let mut spans = vec![
        Span::styled(
            format!(" {} ", state.mode),
            Style::default()
                .fg(Color::Black)
                .bg(mode_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled("Budget ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("${:.2}", state.budget),
            Style::default().fg(Color::White),
        ),
        Span::raw("  "),
        Span::styled("Invested ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("${:.2}", state.invested),
            Style::default().fg(Color::White),
        ),
        Span::raw("  "),
        Span::styled("Avail ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("${:.2}", state.available),
            Style::default().fg(Color::White),
        ),
        Span::raw("  "),
        Span::styled("PnL ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("${:+.2}", state.realized_pnl),
            Style::default().fg(pnl_color),
        ),
        Span::raw("  "),
        Span::styled("DD ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{:.1}%", state.drawdown_pct),
            Style::default().fg(dd_color),
        ),
        Span::raw("  "),
        Span::styled("SOL ", Style::default().fg(Color::DarkGray)),
        Span::styled(
            format!("{:.3}", state.sol_balance),
            Style::default().fg(Color::White),
        ),
        Span::raw("  "),
        Span::styled(
            format!("t{}", state.tick),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw(" "),
        Span::styled(uptime_str, Style::default().fg(Color::DarkGray)),
    ];

    // Status indicators
    if state.paused {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            "PAUSED",
            Style::default()
                .fg(COLOR_WARNING)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if state.cb_active {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            "CB ACTIVE",
            Style::default()
                .fg(COLOR_NEGATIVE)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let title = format!(
        "flowpilot edge  {}/{} closed  {:.0}% win",
        state.positions.len(),
        state.closed_count,
        state.win_rate * 100.0,
    );

    let paragraph = Paragraph::new(Line::from(spans))
        .block(Block::default().borders(Borders::ALL).title(title));

    f.render_widget(paragraph, area);
}

/// Format uptime seconds into a human-readable string.
fn format_uptime(secs: i64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h > 0 {
        format!("{}h{}m", h, m)
    } else {
        format!("{}m", m)
    }
}
