use std::path::Path;

use crate::cache_store::CacheStore;

const FEEDBACK_PROBABILITY: f64 = 0.05;
const FEEDBACK_COOLDOWN_SECONDS: i64 = 3_600;
const FEEDBACK_RESPONDED_COOLDOWN_SECONDS: i64 = 86_400;
pub const FEEDBACK_SNOOZED_COOLDOWN_SECONDS: i64 = 604_800;
const MIN_USER_MESSAGES_FOR_FEEDBACK: usize = 3;

const CACHE_SECTION: &str = "user_feedback";
const LAST_SHOWN_KEY: &str = "last_shown_at";
const RESPONDED_AT_KEY: &str = "responded_at";
const SNOOZED_AT_KEY: &str = "snoozed_at";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackAction {
    Asked,
    Given,
    Snoozed,
}

impl FeedbackAction {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "asked" => Some(Self::Asked),
            "given" => Some(Self::Given),
            "snoozed" => Some(Self::Snoozed),
            _ => None,
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::Asked => LAST_SHOWN_KEY,
            Self::Given => RESPONDED_AT_KEY,
            Self::Snoozed => SNOOZED_AT_KEY,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FeedbackCache {
    store: CacheStore,
}

impl FeedbackCache {
    #[must_use]
    pub fn new(vibe_home: &Path) -> Self {
        Self {
            store: CacheStore::new(vibe_home),
        }
    }

    #[must_use]
    pub fn should_show(
        &self,
        telemetry_active: bool,
        is_mistral_model: bool,
        user_message_count: usize,
        now: i64,
        roll: f64,
    ) -> bool {
        if !telemetry_active || !is_mistral_model {
            return false;
        }
        if user_message_count < MIN_USER_MESSAGES_FOR_FEEDBACK {
            return false;
        }
        if self.within_cooldown(now) {
            return false;
        }
        roll <= FEEDBACK_PROBABILITY
    }

    pub fn record(&self, action: FeedbackAction, now: i64) {
        let mut data = toml::Table::new();
        data.insert(action.key().to_owned(), toml::Value::Integer(now));
        self.store.write_section(CACHE_SECTION, data);
    }

    fn within_cooldown(&self, now: i64) -> bool {
        let section = self.store.read_section(CACHE_SECTION);
        let stamp = |key: &str| section.get(key).and_then(toml::Value::as_integer);
        if stamp(SNOOZED_AT_KEY)
            .is_some_and(|snoozed| now - snoozed < FEEDBACK_SNOOZED_COOLDOWN_SECONDS)
        {
            return true;
        }
        if stamp(RESPONDED_AT_KEY)
            .is_some_and(|responded| now - responded < FEEDBACK_RESPONDED_COOLDOWN_SECONDS)
        {
            return true;
        }
        stamp(LAST_SHOWN_KEY)
            .is_some_and(|shown| shown > 0 && now - shown < FEEDBACK_COOLDOWN_SECONDS)
    }
}

#[must_use]
pub fn uniform_roll() -> f64 {
    crate::session_id::random_unit().unwrap_or(1.0)
}
