//! Positions table widget — symbol, entry$, PnL%, age, source, peak%.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell, Row, Table};

use crate::app::{PanelFocus, TuiApp};
use flowpilot_edge::types::TuiState;

/// GitHub Dark Colorblind palette.
const COLOR_POSITIVE: Color = Color::Rgb(88, 166, 255); // blue
const COLOR_NEGATIVE: Color = Color::Rgb(219, 109, 40); // orange

/// Render the positions table.
pub fn render(f: &mut Frame, area: Rect, state: &TuiState, app: &TuiApp) {
    let focused = app.focus == PanelFocus::Positions;
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let header = Row::new(vec![
        Cell::from("Symbol"),
        Cell::from("Entry $"),
        Cell::from("PnL %"),
        Cell::from("Age"),
        Cell::from("Source"),
        Cell::from("Peak %"),
    ])
    .style(
        Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    )
    .height(1);

    let rows: Vec<Row> = state
        .positions
        .iter()
        .enumerate()
        .map(|(i, pos)| {
            let pnl_color = if pos.pnl_pct >= 0.0 {
                COLOR_POSITIVE
            } else {
                COLOR_NEGATIVE
            };

            let age_str = format_age(pos.age_secs);
            let source_short = truncate(&pos.source, 12);

            let style = if app.selected_position == Some(i) {
                Style::default().bg(Color::Rgb(48, 48, 48))
            } else {
                Style::default()
            };

            Row::new(vec![
                Cell::from(truncate(&pos.symbol, 10)),
                Cell::from(format!("${:.2}", pos.entry_usd)),
                Cell::from(format!("{:+.1}%", pos.pnl_pct)).style(Style::default().fg(pnl_color)),
                Cell::from(age_str),
                Cell::from(source_short),
                Cell::from(format!("{:+.1}%", pos.highest_pct))
                    .style(Style::default().fg(Color::DarkGray)),
            ])
            .style(style)
        })
        .collect();

    let title = format!("Positions ({})", state.positions.len());
    let table = Table::new(
        rows,
        [
            ratatui::layout::Constraint::Length(11),
            ratatui::layout::Constraint::Length(9),
            ratatui::layout::Constraint::Length(8),
            ratatui::layout::Constraint::Length(6),
            ratatui::layout::Constraint::Length(13),
            ratatui::layout::Constraint::Length(8),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title),
    );

    f.render_widget(table, area);
}

/// Format age in seconds to human-readable (e.g. "2m", "1h5m").
fn format_age(secs: i64) -> String {
    let m = secs / 60;
    let h = m / 60;
    if h > 0 {
        format!("{}h{}m", h, m % 60)
    } else {
        format!("{}m", m)
    }
}

/// Truncate a string to `max` characters.
fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}…", &s[..max - 1])
    }
}
