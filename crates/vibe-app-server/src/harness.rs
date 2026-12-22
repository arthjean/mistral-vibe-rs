use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessSelectionSource {
    Flag,
    Default,
    FlagLegacy,
}

impl HarnessSelectionSource {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Default => "default",
            Self::FlagLegacy => "flag-legacy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessSelection {
    pub use_unified: bool,
    pub source: HarnessSelectionSource,
}

impl Default for HarnessSelection {
    fn default() -> Self {
        Self {
            use_unified: false,
            source: HarnessSelectionSource::Default,
        }
    }
}

impl HarnessSelection {
    #[must_use]
    pub fn resolve(experimental_harness: bool, legacy_harness: bool) -> Self {
        if legacy_harness {
            return Self {
                use_unified: false,
                source: HarnessSelectionSource::FlagLegacy,
            };
        }
        Self {
            use_unified: true,
            source: if experimental_harness {
                HarnessSelectionSource::Flag
            } else {
                HarnessSelectionSource::Default
            },
        }
    }

    #[must_use]
    pub fn config_read_fields(&self) -> [(&'static str, Value); 2] {
        [
            ("startupIssue", Value::Null),
            ("harnessSelectionSource", json!(self.source.as_str())),
        ]
    }
}

#[cfg(test)]
mod harness_tests;
