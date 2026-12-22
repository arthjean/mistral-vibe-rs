use serde::Deserialize;
use vibe_core::time::UtcTimestamp;

use super::diagnostics::{debug_log_line, log_level_color};
use super::interaction::{Overlay, OverlayItem, OverlayKind};

pub const PAGE_SIZE: usize = 30;
pub const POLL_INTERVAL_MS: u64 = 500;

fn epoch_seconds(timestamp: &str) -> Option<u64> {
    let micros = UtcTimestamp::parse_iso8601(timestamp)?.micros_since_epoch();
    u64::try_from(micros.div_euclid(1_000_000)).ok()
}

#[derive(Debug, Deserialize)]
pub struct LogPage {
    logs: LogWindow,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogWindow {
    entries: Vec<LogEntry>,
    has_more: bool,
}

#[derive(Debug, Deserialize)]
struct LogEntry {
    id: String,
    timestamp: String,
    level: String,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LogLine {
    id: String,
    color: &'static str,
    text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DebugConsole {
    lines: Vec<LogLine>,
    next_offset: usize,
    visible_from: usize,
    drained: bool,
    pinned: bool,
    polled_at_ms: u64,
}

impl DebugConsole {
    #[must_use]
    pub fn next_offset(&self) -> usize {
        self.next_offset
    }

    #[must_use]
    pub fn has_older(&self) -> bool {
        self.visible_from > 0
    }

    pub fn load_older(&mut self) -> bool {
        if self.visible_from == 0 {
            return false;
        }
        self.visible_from = self.visible_from.saturating_sub(PAGE_SIZE);
        self.pinned = true;
        true
    }

    #[must_use]
    pub fn poll_due(&self, now_ms: u64) -> bool {
        !self.drained || now_ms.saturating_sub(self.polled_at_ms) >= POLL_INTERVAL_MS
    }

    pub fn absorb(&mut self, page: LogPage, now_ms: u64) {
        self.polled_at_ms = now_ms;
        let LogWindow { entries, has_more } = page.logs;
        self.drained = !has_more;
        let followed_tail = !self.pinned;
        self.next_offset = self.next_offset.saturating_add(entries.len());
        for entry in entries {
            if self.lines.iter().any(|line| line.id == entry.id) {
                continue;
            }
            let text = debug_log_line(
                epoch_seconds(&entry.timestamp).unwrap_or_default(),
                &entry.level,
                &entry.message,
            );
            self.lines.push(LogLine {
                id: entry.id,
                color: log_level_color(&entry.level),
                text,
            });
        }
        if followed_tail {
            self.visible_from = self.lines.len().saturating_sub(PAGE_SIZE);
        }
    }

    #[must_use]
    pub fn overlay(&self, selected: Option<&str>) -> Overlay {
        let mut items = self
            .lines
            .iter()
            .skip(self.visible_from)
            .map(|line| OverlayItem::new(line.id.clone(), line.color, line.text.clone(), false))
            .collect::<Vec<_>>();
        if items.is_empty() {
            items.push(OverlayItem::new(
                "empty",
                "No debug events",
                "The runtime log buffer is empty",
                true,
            ));
        }
        let mut overlay = Overlay::new(OverlayKind::Debug, "Debug console", items);
        if self.has_older() {
            overlay.notice = Some("PgUp loads older entries".to_owned());
        }
        if let Some(selected) = selected {
            overlay.select_by_id(selected);
        }
        overlay
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn absorb(console: &mut DebugConsole, page: serde_json::Value, now_ms: u64) {
        console.absorb(
            serde_json::from_value(page).expect("a published page"),
            now_ms,
        );
    }

    fn page(ids: &[usize], has_more: bool) -> serde_json::Value {
        json!({"logs": {
            "entries": ids.iter().map(|index| json!({
                "id": format!("log-{index}"),
                "timestamp": UtcTimestamp::from_micros_since_epoch(
                    (1_754_179_200 + i64::try_from(*index).unwrap_or_default()) * 1_000_000,
                )
                .to_iso8601(),
                "level": if index % 2 == 0 { "INFO" } else { "ERROR" },
                "message": format!("entry {index}"),
            })).collect::<Vec<_>>(),
            "hasMore": has_more,
        }})
    }

    #[test]
    fn polling_appends_only_unseen_entries_and_advances_the_read_cursor() {
        let mut console = DebugConsole::default();
        absorb(&mut console, page(&[0, 1], true), 0);
        assert_eq!(console.next_offset(), 2);
        absorb(&mut console, page(&[0, 1], false), POLL_INTERVAL_MS);
        assert_eq!(console.overlay(None).items.len(), 2);
        absorb(&mut console, page(&[2], false), POLL_INTERVAL_MS * 2);
        let overlay = console.overlay(None);
        assert_eq!(overlay.items.len(), 3);
        assert_eq!(
            overlay.items[2].description,
            "2025-08-03 00:00:02 INFO     entry 2"
        );
    }

    #[test]
    fn the_window_follows_the_tail_until_the_operator_pages_back() {
        let mut console = DebugConsole::default();
        let ids = (0..PAGE_SIZE + 5).collect::<Vec<_>>();
        absorb(&mut console, page(&ids, false), 0);
        assert_eq!(console.overlay(None).items.len(), PAGE_SIZE);
        assert!(console.has_older());
        assert!(console.load_older());
        assert!(!console.has_older());
        assert_eq!(console.overlay(None).items.len(), PAGE_SIZE + 5);
        absorb(&mut console, page(&[100], false), POLL_INTERVAL_MS);
        assert_eq!(console.overlay(None).items.len(), PAGE_SIZE + 6);
        assert!(!console.load_older());
    }

    #[test]
    fn an_empty_buffer_stays_selectable_and_the_selection_survives_a_refresh() {
        let console = DebugConsole::default();
        let overlay = console.overlay(None);
        assert_eq!(overlay.items.len(), 1);
        assert_eq!(overlay.items[0].label, "No debug events");

        let mut console = DebugConsole::default();
        absorb(&mut console, page(&[0, 1, 2], false), 0);
        let overlay = console.overlay(Some("log-1"));
        assert_eq!(
            overlay.selected_item().map(|item| item.id.as_str()),
            Some("log-1")
        );
    }

    #[test]
    fn polling_is_bounded_by_the_reference_interval_once_the_buffer_is_drained() {
        let mut console = DebugConsole::default();
        assert!(console.poll_due(0));
        absorb(&mut console, page(&[0], false), 1_000);
        assert!(!console.poll_due(1_400));
        assert!(console.poll_due(1_500));
        absorb(&mut console, page(&[1], true), 2_000);
        assert!(console.poll_due(2_001), "an undrained buffer keeps reading");
    }
}
