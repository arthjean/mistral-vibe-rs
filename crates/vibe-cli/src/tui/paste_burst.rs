use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use super::shortcuts::{accepts_key_event, typed_key};

#[cfg(test)]
mod paste_burst_tests;

pub(super) const BURST_WINDOW: Duration = Duration::from_millis(8);

pub(super) const BURST_SILENCE: Duration = Duration::from_millis(30);

const BURST_KEYS: usize = 3;

const SHORT_BURST: usize = 16;

pub(super) struct PasteBurst {
    enabled: bool,
    held: Vec<(KeyEvent, Instant)>,
    burst: Option<(String, Instant)>,
    typed: Option<Vec<KeyEvent>>,
    ready: VecDeque<Event>,
}

impl PasteBurst {
    pub(super) fn for_platform() -> Self {
        Self::new(cfg!(windows))
    }

    pub(super) const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            held: Vec::new(),
            burst: None,
            typed: None,
            ready: VecDeque::new(),
        }
    }

    pub(super) fn push(&mut self, event: Event, now: Instant) {
        if !self.enabled {
            self.ready.push_back(event);
            return;
        }
        self.release_stale_keys(now);
        let key = match event {
            Event::Key(key) if accepts_key_event(key.kind) => key,
            Event::Key(_) if self.is_collecting() => return,
            event => {
                self.release();
                self.ready.push_back(event);
                return;
            }
        };
        let mut text = String::new();
        if !extend_burst(&mut text, key) {
            self.release();
            self.ready.push_back(Event::Key(key));
            return;
        }
        if let Some((burst, last)) = &mut self.burst {
            burst.push_str(&text);
            *last = now;
            self.typed = self
                .typed
                .take()
                .filter(|keys| keys.len() + 1 < SHORT_BURST && is_character(key))
                .map(|mut keys| {
                    keys.push(key);
                    keys
                });
            return;
        }
        self.held.push((key, now));
        if self.held.len() >= BURST_KEYS {
            let keys = self.held.drain(..).map(|(key, _)| key).collect::<Vec<_>>();
            let mut opened = String::new();
            for key in &keys {
                extend_burst(&mut opened, *key);
            }
            self.burst = Some((opened, now));
            self.typed = keys.iter().copied().all(is_character).then_some(keys);
        }
    }

    pub(super) fn push_queued(&mut self, event: Event, now: Instant) {
        for (_, read_at) in &mut self.held {
            *read_at = now;
        }
        self.push(event, now);
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if let Some((_, last)) = &self.burst
            && now.saturating_duration_since(*last) >= BURST_SILENCE
        {
            self.release();
        }
        self.release_stale_keys(now);
    }

    fn release_stale_keys(&mut self, now: Instant) {
        let stale = self
            .held
            .iter()
            .take_while(|(_, at)| now.saturating_duration_since(*at) >= BURST_WINDOW)
            .count();
        self.ready
            .extend(self.held.drain(..stale).map(|(key, _)| Event::Key(key)));
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match (&self.burst, self.held.first()) {
            (Some((_, last)), _) => Some(*last + BURST_SILENCE),
            (None, Some((_, at))) => Some(*at + BURST_WINDOW),
            (None, None) => None,
        }
    }

    pub(super) fn is_collecting(&self) -> bool {
        self.burst.is_some() || !self.held.is_empty()
    }

    pub(super) fn next_ready(&mut self) -> Option<Event> {
        self.ready.pop_front()
    }

    fn release(&mut self) {
        if let Some((text, _)) = self.burst.take() {
            match self.typed.take() {
                Some(keys) => self.ready.extend(keys.into_iter().map(Event::Key)),
                None => self.ready.push_back(Event::Paste(text)),
            }
        }
        self.ready
            .extend(self.held.drain(..).map(|(key, _)| Event::Key(key)));
    }
}

fn is_character(key: KeyEvent) -> bool {
    let key = typed_key(key);
    matches!(key.code, KeyCode::Char(_)) && key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

fn extend_burst(text: &mut String, key: KeyEvent) -> bool {
    let key = typed_key(key);
    let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
    let line_feed = key.modifiers == KeyModifiers::CONTROL
        && matches!(key.code, KeyCode::Enter | KeyCode::Char('j'));
    match key.code {
        KeyCode::Char(character) if plain => text.push(character),
        KeyCode::Enter if plain => text.push('\n'),
        _ if line_feed => text.push('\n'),
        KeyCode::Tab if plain => text.push('\t'),
        KeyCode::Esc if key.modifiers.is_empty() => {}
        _ => return false,
    }
    true
}
