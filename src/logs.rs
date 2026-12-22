//! Bounded in-memory log ring.
//!
//! Captures `tracing` events so MCP can show recent errors and slowness warnings without `docker
//! compose logs`. The ring lives **as long as the process** and drops its oldest entry when full;
//! nothing is written to disk and no user ids/URLs/tokens are parsed.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Events kept in the ring. About 512 lines, at a few per card, cover the last few minutes at a
/// modest RSS cost.
pub const CAPACITY: usize = 512;
const MAX_MESSAGE_CHARS: usize = 4_096;
const MAX_FIELD_CHARS: usize = 1_024;

/// A single captured log event.
#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    /// Increasing sequence number within the process (reset on restart).
    pub seq: u64,
    /// Unix timestamp (milliseconds).
    pub at_ms: u64,
    /// `trace` / `debug` / `info` / `warn` / `error`.
    pub level: &'static str,
    /// The `tracing` target (module path).
    pub target: String,
    pub message: String,
    /// Structured fields (`url=…`, `capacity=…`); omitted when empty.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
}

impl LogEntry {
    pub fn level_rank(&self) -> u8 {
        rank_of(self.level)
    }
}

static ENTRIES: LazyLock<Mutex<VecDeque<LogEntry>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(CAPACITY)));
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Returns the newest `limit` entries at `min_level` and above, newest first. `limit` is capped at
/// `CAPACITY`.
pub fn recent(limit: usize, min_level: &str) -> Vec<LogEntry> {
    let minimum = parse_level(min_level).unwrap_or(2);
    let limit = limit.clamp(1, CAPACITY);
    let entries = ENTRIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    entries
        .iter()
        .rev()
        .filter(|entry| entry.level_rank() >= minimum)
        .take(limit)
        .cloned()
        .collect()
}

/// Total events in the ring (diagnostics/tests).
pub fn len() -> usize {
    ENTRIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len()
}

/// `tracing` layer that writes each event's level, target and fields to the ring.
///
/// Added to `tracing_subscriber::registry()` (see `main.rs`); it logs nothing itself, so there is
/// no feedback loop.
#[derive(Debug, Default, Clone, Copy)]
pub struct CaptureLayer;

impl<S: Subscriber> Layer<S> for CaptureLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);

        let metadata = event.metadata();
        let entry = LogEntry {
            seq: SEQUENCE.fetch_add(1, Ordering::Relaxed),
            at_ms: crate::utils::unix_millis(),
            level: level_name(*metadata.level()),
            target: metadata.target().to_string(),
            message: truncate(visitor.message.unwrap_or_default(), MAX_MESSAGE_CHARS),
            fields: visitor
                .fields
                .into_iter()
                .map(|(key, value)| (key, truncate(value, MAX_FIELD_CHARS)))
                .collect(),
        };

        let mut entries = ENTRIES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entries.len() >= CAPACITY {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
}

#[derive(Default)]
struct FieldVisitor {
    message: Option<String>,
    fields: BTreeMap<String, String>,
}

impl FieldVisitor {
    fn record(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = Some(value);
        } else {
            self.fields.insert(field.name().to_string(), value);
        }
    }
}

impl Visit for FieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.record(field, value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.record(field, format!("{value:?}"));
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::TRACE => "trace",
        Level::DEBUG => "debug",
        Level::INFO => "info",
        Level::WARN => "warn",
        Level::ERROR => "error",
    }
}

/// Converts a text level to a numeric order (for comparison).
pub fn parse_level(raw: &str) -> Option<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "trace" => Some(0),
        "debug" => Some(1),
        "info" => Some(2),
        "warn" | "warning" => Some(3),
        "error" => Some(4),
        _ => None,
    }
}

fn rank_of(level: &str) -> u8 {
    parse_level(level).unwrap_or(2)
}

/// Cuts by characters without breaking UTF-8 boundaries.
fn truncate(mut text: String, max_chars: usize) -> String {
    if let Some((end, _)) = text.char_indices().nth(max_chars) {
        text.truncate(end);
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::info;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn captures_message_and_fields_with_level_filtering() {
        let subscriber = tracing_subscriber::registry().with(CaptureLayer);
        tracing::subscriber::with_default(subscriber, || {
            info!(url = "https://example.test/post/1", "test-log-capture");
        });

        let entries = recent(CAPACITY, "info");
        let found = entries
            .iter()
            .find(|entry| entry.message == "test-log-capture")
            .expect("the captured log must be found");
        assert_eq!(found.level, "info");
        assert_eq!(
            found.fields.get("url").map(String::as_str),
            Some("https://example.test/post/1")
        );

        assert!(
            recent(1, "error")
                .iter()
                .all(|entry| entry.level_rank() >= 4),
            "the min_level filter must return nothing below error"
        );
    }

    #[test]
    fn level_names_are_parsed_and_unknown_values_rejected() {
        assert_eq!(parse_level("WARN"), Some(3));
        assert_eq!(parse_level(" warning "), Some(3));
        assert_eq!(parse_level("belki"), None);
        assert!(rank_of("error") > rank_of("info"));
    }

    #[test]
    fn truncation_respects_utf8_boundaries() {
        let text = truncate("a very long text".repeat(10), 5);
        assert_eq!(text.chars().count(), 6, "5 characters + the cut mark");
    }

    #[test]
    fn ring_is_bounded() {
        let subscriber = tracing_subscriber::registry().with(CaptureLayer);
        tracing::subscriber::with_default(subscriber, || {
            for index in 0..(CAPACITY + 40) {
                info!(index, "bounded-ring-test");
            }
        });
        assert!(len() <= CAPACITY);
    }
}
