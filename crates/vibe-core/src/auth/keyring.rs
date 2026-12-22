use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use thiserror::Error;

use crate::sync::lock;

#[cfg(any(windows, test))]
mod win_vault;

pub const KEYRING_SERVICE: &str = "ai.mistral.vibe";
pub const LEGACY_KEYRING_SERVICES: &[&str] = &["vibe"];
pub const PRIOR_BUILD_KEYRING_SERVICE: &str = "mistral-vibe-rs";
pub const DISABLE_KEYRING_ENV_VAR: &str = "VIBE_TEST_DISABLE_KEYRING";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KeyringFailure {
    #[error("no credential entry exists under this service and account")]
    NoEntry,
    #[error("no OS credential store is available on this host")]
    NoBackend,
    #[error("the OS credential store failed: {0}")]
    Backend(String),
}

pub trait KeyringBackend: Send + Sync {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, KeyringFailure>;
    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringFailure>;
    fn delete(&self, service: &str, account: &str) -> Result<(), KeyringFailure>;
}

pub const KEYRING_BACKEND_ENV_VAR: &str = "PYTHON_KEYRING_BACKEND";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorelessBackend {
    Fail,
    Null,
}

impl StorelessBackend {
    #[must_use]
    pub fn named(value: Option<&str>, macos: bool) -> Option<Self> {
        if macos {
            return None;
        }
        match value? {
            "keyring.backends.fail.Keyring" => Some(Self::Fail),
            "keyring.backends.null.Keyring" => Some(Self::Null),
            _ => None,
        }
    }

    fn from_env() -> Option<Self> {
        let value = std::env::var(KEYRING_BACKEND_ENV_VAR).ok();
        Self::named(value.as_deref(), cfg!(target_os = "macos"))
    }

    fn get(self) -> Result<Option<String>, KeyringFailure> {
        match self {
            Self::Fail => Err(KeyringFailure::NoBackend),
            Self::Null => Ok(None),
        }
    }

    fn write(self) -> Result<(), KeyringFailure> {
        match self {
            Self::Fail => Err(KeyringFailure::NoBackend),
            Self::Null => Ok(()),
        }
    }
}

pub struct NativeKeyringBackend {
    serialization: Mutex<()>,
    storeless: Option<StorelessBackend>,
}

impl Default for NativeKeyringBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeKeyringBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::with_storeless(StorelessBackend::from_env())
    }

    #[must_use]
    pub fn with_storeless(storeless: Option<StorelessBackend>) -> Self {
        Self {
            serialization: Mutex::new(()),
            storeless,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn entry(service: &str, account: &str) -> Result<keyring::Entry, KeyringFailure> {
    keyring::Entry::new(service, account).map_err(map_native_error)
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(super) fn map_native_error(error: keyring::Error) -> KeyringFailure {
    match error {
        keyring::Error::NoEntry => KeyringFailure::NoEntry,
        keyring::Error::NoDefaultStore | keyring::Error::NoStorageAccess(_) => {
            KeyringFailure::NoBackend
        }
        other => KeyringFailure::Backend(other.to_string()),
    }
}

impl KeyringBackend for NativeKeyringBackend {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, KeyringFailure> {
        if let Some(storeless) = self.storeless {
            return storeless.get();
        }
        let _guard = lock(&self.serialization);
        #[cfg(target_os = "windows")]
        {
            win_vault::WinVaultLayout::new(win_vault::NativeTargets).get(service, account)
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            match entry(service, account)?.get_password() {
                Ok(secret) => Ok(Some(secret)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(map_native_error(error)),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (service, account);
            Err(KeyringFailure::NoBackend)
        }
    }

    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringFailure> {
        if let Some(storeless) = self.storeless {
            return storeless.write();
        }
        let _guard = lock(&self.serialization);
        #[cfg(target_os = "windows")]
        {
            win_vault::WinVaultLayout::new(win_vault::NativeTargets).set(service, account, secret)
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            entry(service, account)?
                .set_password(secret)
                .map_err(map_native_error)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (service, account, secret);
            Err(KeyringFailure::NoBackend)
        }
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeyringFailure> {
        if let Some(storeless) = self.storeless {
            return storeless.write();
        }
        let _guard = lock(&self.serialization);
        #[cfg(target_os = "windows")]
        {
            win_vault::WinVaultLayout::new(win_vault::NativeTargets).delete(service, account)
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            entry(service, account)?
                .delete_credential()
                .map_err(map_native_error)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = (service, account);
            Err(KeyringFailure::NoBackend)
        }
    }
}

#[derive(Default)]
pub struct MemoryKeyringBackend {
    entries: Mutex<BTreeMap<(String, String), String>>,
}

impl MemoryKeyringBackend {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn entries(&self) -> BTreeMap<(String, String), String> {
        lock(&self.entries).clone()
    }
}

impl KeyringBackend for MemoryKeyringBackend {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, KeyringFailure> {
        let entries = lock(&self.entries);
        Ok(entries
            .get(&(service.to_owned(), account.to_owned()))
            .cloned())
    }

    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringFailure> {
        lock(&self.entries).insert((service.to_owned(), account.to_owned()), secret.to_owned());
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeyringFailure> {
        lock(&self.entries)
            .remove(&(service.to_owned(), account.to_owned()))
            .map(drop)
            .ok_or(KeyringFailure::NoEntry)
    }
}

pub struct KeyringStore {
    backend: Arc<dyn KeyringBackend>,
    disabled: bool,
    cache: Mutex<BTreeMap<String, Option<String>>>,
}

impl KeyringStore {
    #[must_use]
    pub fn new(backend: Box<dyn KeyringBackend>) -> Self {
        Self::shared(Arc::from(backend), false)
    }

    pub(super) fn shared(backend: Arc<dyn KeyringBackend>, disabled: bool) -> Self {
        Self {
            backend,
            disabled,
            cache: Mutex::new(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn native() -> Self {
        Self::shared(
            Arc::new(NativeKeyringBackend::new()),
            std::env::var(DISABLE_KEYRING_ENV_VAR).as_deref() == Ok("1"),
        )
    }

    #[must_use]
    pub fn disabled(backend: Box<dyn KeyringBackend>) -> Self {
        Self::shared(Arc::from(backend), true)
    }

    fn read_services() -> impl Iterator<Item = &'static str> {
        std::iter::once(KEYRING_SERVICE)
            .chain(LEGACY_KEYRING_SERVICES.iter().copied())
            .chain(std::iter::once(PRIOR_BUILD_KEYRING_SERVICE))
    }

    fn cache_insert(&self, account: &str, value: Option<String>) -> Option<String> {
        if account.is_empty() {
            return value;
        }
        lock(&self.cache)
            .entry(account.to_owned())
            .or_insert(value)
            .clone()
    }

    fn cache_forget(&self, account: &str) {
        if account.is_empty() {
            return;
        }
        lock(&self.cache).remove(account);
    }

    #[must_use]
    pub fn get_api_key(&self, account: &str) -> Option<String> {
        self.read(account, true).ok().flatten()
    }

    pub(super) fn read(
        &self,
        account: &str,
        search_legacy: bool,
    ) -> Result<Option<String>, KeyringFailure> {
        if account.is_empty() || self.disabled {
            return Ok(None);
        }
        if let Some(cached) = lock(&self.cache).get(account) {
            return Ok(cached.clone());
        }
        let services = if search_legacy { usize::MAX } else { 1 };
        for service in Self::read_services().take(services) {
            if let Some(secret) = self.backend.get(service, account)? {
                if service != KEYRING_SERVICE {
                    self.migrate_legacy_entry(account, &secret, service);
                }
                return Ok(self.cache_insert(account, Some(secret)));
            }
        }
        Ok(self.cache_insert(account, None))
    }

    fn migrate_legacy_entry(&self, account: &str, secret: &str, source_service: &str) {
        if self.backend.set(KEYRING_SERVICE, account, secret).is_err() {
            return;
        }
        let _ = self.backend.delete(source_service, account);
    }

    pub fn set_api_key(&self, account: &str, secret: &str) -> Result<(), KeyringFailure> {
        if self.disabled {
            self.cache_forget(account);
            return Err(KeyringFailure::Backend(
                "the keyring is disabled for this run".to_owned(),
            ));
        }
        if let Err(error) = self.backend.set(KEYRING_SERVICE, account, secret) {
            self.cache_forget(account);
            return Err(error);
        }
        for service in LEGACY_KEYRING_SERVICES
            .iter()
            .copied()
            .chain(std::iter::once(PRIOR_BUILD_KEYRING_SERVICE))
        {
            let _ = self.backend.delete(service, account);
        }
        self.cache_forget(account);
        self.cache_insert(account, Some(secret.to_owned()));
        Ok(())
    }

    pub fn delete_api_key(&self, account: &str) -> Result<(), KeyringFailure> {
        if self.disabled {
            self.cache_forget(account);
            return Ok(());
        }
        let mut missing = false;
        let mut operation_error = None;
        let mut deleted = false;
        for service in Self::read_services() {
            match self.backend.delete(service, account) {
                Ok(()) => deleted = true,
                Err(KeyringFailure::NoEntry) => missing = true,
                Err(error) => {
                    if operation_error.is_none() {
                        operation_error = Some(error);
                    }
                }
            }
        }
        self.cache_forget(account);
        if let Some(error) = operation_error {
            return Err(error);
        }
        if !deleted && missing {
            return Err(KeyringFailure::NoEntry);
        }
        Ok(())
    }
}
