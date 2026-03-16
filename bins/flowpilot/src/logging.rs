use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::FmtContext;
use tracing_subscriber::fmt::format::{self, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

/// Custom tracing formatter that colorizes log lines by action type.
/// Deuteranopia-safe palette: no red/green distinction.
pub struct EdgeFormatter;

/// Visitor that extracts the `message` field from a tracing event.
struct MessageVisitor<'a>(&'a mut String);

impl tracing::field::Visit for MessageVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            use std::fmt::Write;
            let _ = write!(self.0, "{:?}", value);
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.0.push_str(value);
        }
    }
}

const RESET: &str = "\x1b[0m";

/// GitHub Dark Colorblind palette (Protanopia & Deuteranopia safe).
/// No red-green distinction. Uses blue, orange, purple, cyan, yellow.
///
/// | Semantic       | Color          | ANSI              |
/// |----------------|----------------|-------------------|
/// | ERROR          | bold orange    | 38;5;208 + bold   |
/// | WARN           | yellow         | 33                |
/// | ENTRY          | bright blue    | 38;5;75           |
/// | EXIT/fill      | bright purple  | 38;5;141          |
/// | trailing stop  | orange         | 38;5;208          |
/// | heartbeat/tick | dim            | 2                 |
/// | startup        | bold white     | 1;37              |
/// | scanner/pump   | cyan           | 36                |
fn detect_color(level: &Level, target: &str, message: &str) -> (&'static str, &'static str) {
    if *level == Level::ERROR {
        return ("\x1b[1;38;5;208m", RESET); // bold orange
    }
    if *level == Level::WARN {
        return ("\x1b[33m", RESET); // yellow
    }

    // Content-based detection (INFO/DEBUG/TRACE)
    if message.contains("ENTRY") {
        return ("\x1b[38;5;75m", RESET); // bright blue (#58a6ff)
    }
    if message.contains("EXIT") || message.contains("trigger fill") {
        return ("\x1b[38;5;141m", RESET); // bright purple (#d2a8ff)
    }
    if message.contains("trailing stop") || message.contains("hard stop") {
        return ("\x1b[38;5;208m", RESET); // orange (#d18616)
    }
    if message.contains("heartbeat") || message.starts_with("[tick") {
        return ("\x1b[2m", RESET); // dim
    }
    if message.contains("starting")
        || message.contains("initialized")
        || message.contains("startup")
    {
        return ("\x1b[1;37m", RESET); // bold white
    }
    if target.contains("scanner") || target.contains("copy_trader") || target.contains("pumpfun") {
        return ("\x1b[36m", RESET); // cyan
    }

    ("", "") // no color override
}

impl<S, N> FormatEvent<S, N> for EdgeFormatter
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: format::Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result {
        // Extract message text for color detection
        let mut message = String::new();
        let mut visitor = MessageVisitor(&mut message);
        event.record(&mut visitor);

        let metadata = event.metadata();
        let (color_start, color_end) = detect_color(metadata.level(), metadata.target(), &message);

        // Write color start
        write!(writer, "{color_start}")?;

        // Timestamp
        let now = chrono::Local::now();
        write!(writer, "{} ", now.format("%Y-%m-%dT%H:%M:%S%.3f"))?;

        // Level
        let level = metadata.level();
        write!(writer, "{level:>5} ")?;

        // Target
        write!(writer, "{}: ", metadata.target())?;

        // Message and fields
        ctx.format_fields(writer.by_ref(), event)?;

        // Reset color and newline
        write!(writer, "{color_end}")?;
        writeln!(writer)
    }
}

/// Create a tracing fmt layer with the edge-aware color formatter.
pub fn edge_log_layer<S>() -> impl tracing_subscriber::Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_thread_ids(false)
        .with_ansi(true)
        .event_format(EdgeFormatter)
}
