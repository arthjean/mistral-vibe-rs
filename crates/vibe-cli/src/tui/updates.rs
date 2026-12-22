use vibe_core::upgrade::UpgradeOutcome;

use crate::update_notifier::{UpdateAvailability, UpdateError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePromptMode {
    Startup,
    CheckUpgrade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateChoice {
    Update,
    Continue,
}

impl UpdateChoice {
    pub const ORDER: [Self; 2] = [Self::Update, Self::Continue];

    #[must_use]
    pub const fn label(self, mode: UpdatePromptMode) -> &'static str {
        match (self, mode) {
            (Self::Update, _) => "Update now",
            (Self::Continue, UpdatePromptMode::Startup) => "Continue with current version",
            (Self::Continue, UpdatePromptMode::CheckUpgrade) => "Cancel upgrade",
        }
    }
}

pub const UPDATE_DIALOG_TITLE: &str = "A new Vibe release is available";

#[must_use]
pub fn version_line(current_version: &str, latest_version: &str) -> String {
    format!("{current_version} → {latest_version}")
}

#[must_use]
pub fn up_to_date_message(current_version: &str) -> String {
    format!("Vibe is already up to date ({current_version}).")
}

#[must_use]
pub fn check_failed_message(reason: &str) -> String {
    format!("✗ Update check failed: {reason}")
}

pub const CACHE_WRITE_FAILED_MESSAGE: &str =
    "✗ Update check failed while writing the update cache.";

#[must_use]
pub fn update_failed_message(current_version: &str) -> String {
    format!(
        "Vibe could not update automatically.\n  Update manually by rerunning the installer from \
         {}, or keep using the current version ({current_version}) for now.",
        crate::distribution::REPOSITORY_URL
    )
}

#[must_use]
pub fn updated_message(previous_version: &str, latest_version: &str) -> String {
    format!(
        "\u{2714} Vibe was updated from {previous_version} to {latest_version}.\n  Run vibe to \
         start using the new version."
    )
}

pub const UPDATING_MESSAGE: &str = "Updating Vibe. Press Ctrl+C to cancel.";

#[must_use]
pub fn whats_new_content() -> Option<&'static str> {
    let content = include_str!("../../whats_new.md").trim();
    (!content.is_empty()).then_some(content)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckUpgradeOutcome {
    UpToDate { message: String },
    Prompt { latest_version: String },
    Failed { message: String },
}

impl CheckUpgradeOutcome {
    #[must_use]
    pub const fn is_failure(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

#[must_use]
pub fn classify_check_upgrade(
    result: Result<Option<UpdateAvailability>, UpdateError>,
    current_version: &str,
) -> CheckUpgradeOutcome {
    match result {
        Ok(None) => CheckUpgradeOutcome::UpToDate {
            message: up_to_date_message(current_version),
        },
        Ok(Some(update)) => CheckUpgradeOutcome::Prompt {
            latest_version: update.latest_version,
        },
        Err(UpdateError::Gateway(reason)) => CheckUpgradeOutcome::Failed {
            message: check_failed_message(&reason),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePromptResult {
    Continue,
    Updated,
    UpdateFailed,
    Quit,
}

impl UpdatePromptResult {
    #[must_use]
    pub const fn from_upgrade(outcome: UpgradeOutcome) -> Self {
        match outcome {
            UpgradeOutcome::Succeeded => Self::Updated,
            UpgradeOutcome::Failed => Self::UpdateFailed,
            UpgradeOutcome::Cancelled => Self::Quit,
        }
    }

    #[must_use]
    pub const fn exit_code(self) -> Option<u8> {
        match self {
            Self::Continue => None,
            Self::Updated | Self::Quit => Some(0),
            Self::UpdateFailed => Some(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::update_notifier::UpdateAvailability;

    use super::*;

    #[test]
    fn check_upgrade_reports_every_reference_outcome() {
        assert_eq!(
            classify_check_upgrade(Ok(None), "2.23.1"),
            CheckUpgradeOutcome::UpToDate {
                message: "Vibe is already up to date (2.23.1).".to_owned()
            }
        );
        assert_eq!(
            classify_check_upgrade(
                Ok(Some(UpdateAvailability {
                    latest_version: "2.24.0".to_owned(),
                    should_notify: true,
                })),
                "2.23.1"
            ),
            CheckUpgradeOutcome::Prompt {
                latest_version: "2.24.0".to_owned()
            }
        );
        let failure = classify_check_upgrade(
            Err(UpdateError::Gateway(
                "The release server could not be reached.".to_owned(),
            )),
            "2.23.1",
        );
        assert_eq!(
            failure,
            CheckUpgradeOutcome::Failed {
                message: "✗ Update check failed: The release server could not be reached."
                    .to_owned()
            }
        );
        assert!(failure.is_failure());
    }

    #[test]
    fn dialog_labels_depend_on_the_prompt_mode() {
        assert_eq!(
            UpdateChoice::Continue.label(UpdatePromptMode::Startup),
            "Continue with current version"
        );
        assert_eq!(
            UpdateChoice::Continue.label(UpdatePromptMode::CheckUpgrade),
            "Cancel upgrade"
        );
        assert_eq!(
            UpdateChoice::Update.label(UpdatePromptMode::Startup),
            "Update now"
        );
        assert_eq!(version_line("2.23.1", "2.24.0"), "2.23.1 → 2.24.0");
    }

    #[test]
    fn the_prompt_publishes_four_outcomes_and_the_reference_exit_codes() {
        assert_eq!(UpdatePromptResult::Continue.exit_code(), None);
        assert_eq!(UpdatePromptResult::Updated.exit_code(), Some(0));
        assert_eq!(UpdatePromptResult::UpdateFailed.exit_code(), Some(1));
        assert_eq!(UpdatePromptResult::Quit.exit_code(), Some(0));
        assert_eq!(
            UpdatePromptResult::from_upgrade(UpgradeOutcome::Succeeded),
            UpdatePromptResult::Updated
        );
        assert_eq!(
            UpdatePromptResult::from_upgrade(UpgradeOutcome::Failed),
            UpdatePromptResult::UpdateFailed
        );
        assert_eq!(
            UpdatePromptResult::from_upgrade(UpgradeOutcome::Cancelled),
            UpdatePromptResult::Quit
        );
        assert_eq!(
            updated_message("2.23.1", "2.24.0"),
            "\u{2714} Vibe was updated from 2.23.1 to 2.24.0.\n  Run vibe to start using the new \
             version."
        );
        assert!(
            update_failed_message("2.23.1").contains(crate::distribution::REPOSITORY_URL),
            "the failed branch must name the manual path this port publishes"
        );
    }

    #[test]
    fn release_notes_are_present_and_bounded() {
        let content = whats_new_content().expect("release notes ship with the binary");
        assert!(content.starts_with("# What's new in v"));
        assert!(!content.ends_with('\n'));
    }
}
