use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use vibe_core::config::DotenvValues;
use vibe_core::sync::lock;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    Light,
    Dark,
    #[default]
    System,
}

pub struct PersistedCredentialStore {
    store: vibe_core::auth::KeyringStore,
    env_file: PathBuf,
    process_env: Mutex<std::collections::BTreeMap<String, String>>,
}

impl PersistedCredentialStore {
    #[must_use]
    pub fn new(env_file: PathBuf) -> Self {
        Self::with_store(env_file, vibe_core::auth::KeyringStore::native())
    }

    #[must_use]
    pub fn with_store(env_file: PathBuf, store: vibe_core::auth::KeyringStore) -> Self {
        Self {
            store,
            env_file,
            process_env: Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn resolve(&self, account: &str) -> Option<String> {
        let overlaid = lock(&self.process_env).get(account).cloned();
        overlaid.or_else(|| self.store.get_api_key(account))
    }

    pub fn persist_report(
        &self,
        env_key: &str,
        backend_is_mistral: bool,
        secret: &str,
        custom_domain: bool,
    ) -> vibe_core::auth::PersistReport {
        let mut overlay = lock(&self.process_env);
        vibe_core::auth::persist_api_key(
            env_key,
            backend_is_mistral,
            secret,
            custom_domain,
            &mut overlay,
            &self.env_file,
            &self.store,
        )
    }
}

pub(crate) fn persisted_credential(vibe_home: &Path, name: &str) -> Option<String> {
    DotenvValues::global(vibe_home)
        .variable(name)
        .filter(|credential| !credential.is_empty())
        .or_else(|| {
            PersistedCredentialStore::new(vibe_core::config::global_env_file(vibe_home))
                .resolve(name)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedTheme {
    Light,
    Dark,
    Unknown,
}

pub trait TerminalThemeDetector {
    fn detect(&self) -> DetectedTheme;
}

pub struct EnvironmentThemeDetector;

impl TerminalThemeDetector for EnvironmentThemeDetector {
    fn detect(&self) -> DetectedTheme {
        detect_terminal_theme(
            std::env::var("VIBE_TERMINAL_THEME").ok().as_deref(),
            std::env::var("COLORFGBG").ok().as_deref(),
        )
    }
}

#[must_use]
pub fn detect_terminal_theme(
    explicit: Option<&str>,
    color_foreground_background: Option<&str>,
) -> DetectedTheme {
    match explicit
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("light") => return DetectedTheme::Light,
        Some("dark") => return DetectedTheme::Dark,
        _ => {}
    }
    let background = color_foreground_background
        .and_then(|value| value.rsplit(';').next())
        .and_then(|value| value.parse::<u8>().ok());
    match background {
        Some(0..=6 | 8) => DetectedTheme::Dark,
        Some(7 | 9..=15) => DetectedTheme::Light,
        _ => DetectedTheme::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTheme {
    pub theme: Theme,
    pub colors_enabled: bool,
}

#[must_use]
pub fn resolve_theme(preference: Theme, detected: DetectedTheme, no_color: bool) -> ResolvedTheme {
    let theme = match (preference, detected) {
        (Theme::System, DetectedTheme::Light) => Theme::Light,
        (Theme::System, DetectedTheme::Dark | DetectedTheme::Unknown) => Theme::Dark,
        (explicit, _) => explicit,
    };
    ResolvedTheme {
        theme,
        colors_enabled: !no_color,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_persisted_store_with_no_keyring_falls_back_to_the_dotenv_file() {
        let temporary = tempfile::tempdir().expect("temporary vibe home");
        let env_file = temporary.path().join(".env");
        let store = PersistedCredentialStore::with_store(
            env_file.clone(),
            vibe_core::auth::KeyringStore::disabled(Box::new(
                vibe_core::auth::NativeKeyringBackend::new(),
            )),
        );
        let report = store.persist_report("MISTRAL_API_KEY", true, "typed-key", false);
        assert_eq!(report.outcome, vibe_core::auth::PersistOutcome::Completed);
        assert_eq!(
            store.resolve("MISTRAL_API_KEY").as_deref(),
            Some("typed-key")
        );
        let contents = fs::read_to_string(&env_file).expect("the fallback file exists");
        assert!(contents.contains("typed-key"));
    }

    #[test]
    fn an_unusable_variable_name_writes_nothing_and_names_the_variable() {
        let temporary = tempfile::tempdir().expect("temporary vibe home");
        let env_file = temporary.path().join(".env");
        let store = PersistedCredentialStore::with_store(
            env_file.clone(),
            vibe_core::auth::KeyringStore::disabled(Box::new(
                vibe_core::auth::NativeKeyringBackend::new(),
            )),
        );
        let report = store.persist_report("BAD=KEY", true, "secret", false);
        assert_eq!(
            report.outcome,
            vibe_core::auth::PersistOutcome::EnvVarError {
                detail: "BAD=KEY".to_owned()
            }
        );
        assert!(!env_file.exists());
        assert!(!format!("{report:?}").contains("secret"));
    }

    #[test]
    fn terminal_theme_detection_is_deterministic_and_keeps_an_unknown_fallback() {
        assert_eq!(
            detect_terminal_theme(Some("light"), Some("15;0")),
            DetectedTheme::Light
        );
        assert_eq!(
            detect_terminal_theme(None, Some("15;0")),
            DetectedTheme::Dark
        );
        assert_eq!(
            detect_terminal_theme(None, Some("0;15")),
            DetectedTheme::Light
        );
        assert_eq!(detect_terminal_theme(None, None), DetectedTheme::Unknown);
        assert!(!resolve_theme(Theme::System, DetectedTheme::Light, true).colors_enabled);
    }

    #[test]
    fn theme_resolution_is_deterministic() {
        assert_eq!(
            resolve_theme(Theme::System, DetectedTheme::Light, true),
            ResolvedTheme {
                theme: Theme::Light,
                colors_enabled: false,
            }
        );
        assert_eq!(
            resolve_theme(Theme::Dark, DetectedTheme::Light, false),
            ResolvedTheme {
                theme: Theme::Dark,
                colors_enabled: true,
            }
        );
    }
}
