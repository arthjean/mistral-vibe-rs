use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::config::DotenvValues;

use super::keyring::KeyringStore;

pub const DEFAULT_MISTRAL_API_ENV_KEY: &str = "MISTRAL_API_KEY";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStateKind {
    SignedOut,
    AuthNotRequired,
    OsKeyring,
    VibeHomeEnvFile,
    ProcessEnv,
    UnsupportedProvider,
}

impl AuthStateKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SignedOut => "signed_out",
            Self::AuthNotRequired => "auth_not_required",
            Self::OsKeyring => "os_keyring",
            Self::VibeHomeEnvFile => "vibe_home_env_file",
            Self::ProcessEnv => "process_env",
            Self::UnsupportedProvider => "unsupported_provider",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthState {
    pub kind: AuthStateKind,
    pub can_use_active_provider: bool,
    pub sign_out_available: bool,
    pub env_key: Option<String>,
}

fn state(
    kind: AuthStateKind,
    can_use_active_provider: bool,
    sign_out_available: bool,
    env_key: Option<&str>,
) -> AuthState {
    AuthState {
        kind,
        can_use_active_provider,
        sign_out_available,
        env_key: env_key.map(str::to_owned),
    }
}

fn dotenv_has_value(env_path: &Path, env_key: &str) -> io::Result<bool> {
    let Ok(metadata) = fs::metadata(env_path) else {
        return Ok(false);
    };
    if !metadata.is_file() && !is_fifo(&metadata) {
        return Ok(false);
    }
    let contents = fs::read_to_string(env_path)?;
    Ok(DotenvValues::parse(&contents)
        .file_variable(env_key)
        .is_some_and(|value| !value.is_empty()))
}

#[cfg(unix)]
fn is_fifo(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    metadata.file_type().is_fifo()
}

#[cfg(not(unix))]
fn is_fifo(_metadata: &fs::Metadata) -> bool {
    false
}

#[must_use]
pub fn resolve_api_key(
    env_key: &str,
    environ: &BTreeMap<String, String>,
    store: &KeyringStore,
) -> Option<String> {
    if env_key.is_empty() {
        return None;
    }
    environ
        .get(env_key)
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| store.get_api_key(env_key))
}

pub fn assess_auth_state(
    env_key: &str,
    env_path: &Path,
    environ: &BTreeMap<String, String>,
    process_env_had_value_before_dotenv_load: bool,
    store: &KeyringStore,
) -> io::Result<AuthState> {
    if env_key.is_empty() {
        return Ok(state(AuthStateKind::AuthNotRequired, true, false, None));
    }
    let keyring_has_value = store
        .get_api_key(env_key)
        .is_some_and(|value| !value.is_empty());
    let current_process_has_value = environ.get(env_key).is_some_and(|value| !value.is_empty());
    let dotenv_has_value = dotenv_has_value(env_path, env_key)?;

    if !current_process_has_value && !keyring_has_value && !dotenv_has_value {
        return Ok(state(AuthStateKind::SignedOut, false, false, Some(env_key)));
    }
    if env_key != DEFAULT_MISTRAL_API_ENV_KEY {
        return Ok(state(
            AuthStateKind::UnsupportedProvider,
            true,
            false,
            Some(env_key),
        ));
    }
    let (kind, sign_out_available) = if process_env_had_value_before_dotenv_load {
        (AuthStateKind::ProcessEnv, false)
    } else if dotenv_has_value {
        (AuthStateKind::VibeHomeEnvFile, true)
    } else if keyring_has_value {
        (AuthStateKind::OsKeyring, true)
    } else {
        (AuthStateKind::ProcessEnv, false)
    };
    Ok(state(kind, true, sign_out_available, Some(env_key)))
}
