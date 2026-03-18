//! Scrollable event log widget — formatted TuiEvent entries.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem};

use crate::app::{PanelFocus, TuiApp};
use flowpilot_edge::types::{TuiEvent, TuiState};

/// GitHub Dark Colorblind palette.
const COLOR_ENTRY: Color = Color::Rgb(88, 166, 255); // blue — new position
const COLOR_EXIT_WIN: Color = Color::Rgb(88, 166, 255); // blue
const COLOR_EXIT_LOSS: Color = Color::Rgb(219, 109, 40); // orange
const COLOR_GRADUATED: Color = Color::Rgb(165, 214, 255); // light blue
const COLOR_SMART: Color = Color::Magenta;
const COLOR_REJECTED: Color = Color::DarkGray;
const COLOR_ALERT: Color = Color::Yellow;

/// Render the event log panel.
pub fn render(f: &mut Frame, area: Rect, _state: &TuiState, app: &TuiApp) {
    let focused = app.focus == PanelFocus::Events;
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let items: Vec<ListItem> = app
        .events
        .iter()
        .rev()
        .skip(app.event_scroll as usize)
        .map(|event| ListItem::new(format_event(event)))
        .collect();

    let title = format!("Events ({})", app.events.len());
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title),
    );

    f.render_widget(list, area);
}

/// Format a TuiEvent into a styled Line for display.
fn format_event(event: &TuiEvent) -> Line<'static> {
    match event {
        TuiEvent::Entry {
            symbol,
            usd,
            source,
        } => Line::from(vec![
            Span::styled(
                "BUY  ",
                Style::default()
                    .fg(COLOR_ENTRY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(symbol.clone(), Style::default().fg(Color::White)),
            Span::styled(format!("  ${usd}"), Style::default().fg(Color::DarkGray)),
            Span::styled(
                format!("  via {source}"),
                Style::default().fg(Color::DarkGray),
            ),
        ]),

        TuiEvent::Exit {
            symbol,
            pnl_pct,
            reason,
        } => {
            let color = if pnl_pct.starts_with('-') {
                COLOR_EXIT_LOSS
            } else {
                COLOR_EXIT_WIN
            };
            Line::from(vec![
                Span::styled(
                    "SELL ",
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(symbol.clone(), Style::default().fg(Color::White)),
                Span::styled(format!("  {pnl_pct}%"), Style::default().fg(color)),
                Span::styled(format!("  {reason}"), Style::default().fg(Color::DarkGray)),
            ])
        }

        TuiEvent::Graduated { mint_prefix } => Line::from(vec![
            Span::styled("GRAD ", Style::default().fg(COLOR_GRADUATED)),
            Span::styled(
                format!("{mint_prefix}…"),
                Style::default().fg(Color::DarkGray),
            ),
        ]),

        TuiEvent::SmartMoney {
            wallet_prefix,
            mint_prefix,
        } => Line::from(vec![
            Span::styled(
                "COPY ",
                Style::default()
                    .fg(COLOR_SMART)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{wallet_prefix}…"),
                Style::default().fg(Color::White),
            ),
            Span::styled(
                format!("  → {mint_prefix}…"),
                Style::default().fg(Color::DarkGray),
            ),
        ]),

        TuiEvent::Rejected { symbols, count } => {
            let sym_str = if symbols.len() > 3 {
                format!("{}, {} +{} more", symbols[0], symbols[1], count - 2)
            } else {
                symbols.join(", ")
            };
            Line::from(vec![
                Span::styled("REJ  ", Style::default().fg(COLOR_REJECTED)),
                Span::styled(sym_str, Style::default().fg(Color::DarkGray)),
            ])
        }

        TuiEvent::Alert { level, message } => {
            let color = match level.as_str() {
                "error" | "critical" => Color::Rgb(219, 109, 40), // orange
                "warning" => COLOR_ALERT,
                _ => Color::White,
            };
            Line::from(vec![
                Span::styled(
                    format!("{:5}", level.to_uppercase()),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {message}"), Style::default().fg(Color::White)),
            ])
        }
    }
}
