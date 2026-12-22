use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use thiserror::Error;

use super::env_file::{remove_env_file_key, write_env_file_key};
use super::keyring::{KeyringFailure, KeyringStore};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersistOutcome {
    Completed,
    EnvVarError { detail: String },
    SaveError { detail: String },
}

impl PersistOutcome {
    #[must_use]
    pub fn as_reference_string(&self) -> String {
        match self {
            Self::Completed => "completed".to_owned(),
            Self::EnvVarError { detail } => format!("env_var_error:{detail}"),
            Self::SaveError { detail } => format!("save_error:{detail}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiKeyAddedEvent {
    pub custom_domain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistReport {
    pub outcome: PersistOutcome,
    pub telemetry: Vec<ApiKeyAddedEvent>,
}

fn report(outcome: PersistOutcome) -> PersistReport {
    PersistReport {
        outcome,
        telemetry: Vec::new(),
    }
}

fn usable_env_key(env_key: &str) -> bool {
    !env_key.contains('=') && !env_key.contains('\0')
}

pub fn persist_api_key(
    env_key: &str,
    backend_is_mistral: bool,
    api_key: &str,
    custom_domain: bool,
    process_env: &mut BTreeMap<String, String>,
    env_file: &Path,
    store: &KeyringStore,
) -> PersistReport {
    if env_key.is_empty() {
        return report(PersistOutcome::EnvVarError {
            detail: "<empty>".to_owned(),
        });
    }
    if !usable_env_key(env_key) {
        return report(PersistOutcome::EnvVarError {
            detail: env_key.to_owned(),
        });
    }
    process_env.insert(env_key.to_owned(), api_key.to_owned());
    match store.set_api_key(env_key, api_key) {
        Ok(()) => {
            let _ = remove_env_file_key(env_file, env_key);
        }
        Err(_) => {
            if let Err(error) = write_env_file_key(env_file, env_key, api_key) {
                return report(PersistOutcome::SaveError {
                    detail: error.to_string(),
                });
            }
        }
    }
    let telemetry = if backend_is_mistral {
        vec![ApiKeyAddedEvent { custom_domain }]
    } else {
        Vec::new()
    };
    PersistReport {
        outcome: PersistOutcome::Completed,
        telemetry,
    }
}

#[derive(Debug, Error)]
pub enum RemoveError {
    #[error("an API key cannot be removed without an environment variable name")]
    EmptyEnvKey,
    #[error("the OS credential store failed while removing the API key: {0}")]
    Keyring(KeyringFailure),
    #[error("the global dotenv could not be rewritten: {0}")]
    EnvFile(#[from] io::Error),
}

pub fn remove_api_key(
    env_key: &str,
    process_env: &mut BTreeMap<String, String>,
    env_file: &Path,
    store: &KeyringStore,
) -> Result<(), RemoveError> {
    if env_key.is_empty() {
        return Err(RemoveError::EmptyEnvKey);
    }
    let keyring_error = match store.delete_api_key(env_key) {
        Ok(()) | Err(KeyringFailure::NoEntry | KeyringFailure::NoBackend) => None,
        Err(error) => Some(error),
    };
    remove_env_file_key(env_file, env_key)?;
    process_env.remove(env_key);
    match keyring_error {
        Some(error) => Err(RemoveError::Keyring(error)),
        None => Ok(()),
    }
}
