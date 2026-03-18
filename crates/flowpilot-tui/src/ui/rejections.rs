//! Rejection feed widget — shows recent entry rejections.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem};

use flowpilot_edge::types::TuiState;

/// Render the rejections panel.
pub fn render(f: &mut Frame, area: Rect, state: &TuiState) {
    let items: Vec<ListItem> = state
        .rejections
        .iter()
        .map(|rej| {
            let ago_str = format_ago(rej.ago_secs);
            ListItem::new(Line::from(vec![
                Span::styled(
                    truncate(&rej.symbol, 10),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("  {}", truncate(&rej.reason, 30)),
                    Style::default().fg(Color::Rgb(100, 100, 100)),
                ),
                Span::styled(
                    format!("  {}", truncate(&rej.source, 8)),
                    Style::default().fg(Color::Rgb(80, 80, 80)),
                ),
                Span::styled(
                    format!("  {ago_str}"),
                    Style::default().fg(Color::Rgb(80, 80, 80)),
                ),
            ]))
        })
        .collect();

    let title = format!("Rejections ({})", state.rejections.len());
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray))
            .title(title),
    );

    f.render_widget(list, area);
}

/// Format seconds-ago into a concise string.
fn format_ago(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else {
        format!("{}h ago", secs / 3600)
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
