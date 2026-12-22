use super::{KeyringBackend, KeyringFailure};

#[cfg(test)]
mod win_vault_tests;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StoredCredential {
    pub(super) user_name: String,
    pub(super) secret: String,
}

pub(super) trait CredentialTargets: Send + Sync {
    fn read(&self, target: &str) -> Result<Option<StoredCredential>, KeyringFailure>;
    fn write(&self, target: &str, user_name: &str, secret: &str) -> Result<(), KeyringFailure>;
    fn remove(&self, target: &str) -> Result<(), KeyringFailure>;
}

pub(super) struct WinVaultLayout<T> {
    targets: T,
}

impl<T> WinVaultLayout<T> {
    pub(super) const fn new(targets: T) -> Self {
        Self { targets }
    }
}

fn compound_target(service: &str, account: &str) -> String {
    format!("{account}@{service}")
}

fn prior_build_target(service: &str, account: &str) -> String {
    format!("{account}.{service}")
}

impl<T: CredentialTargets> KeyringBackend for WinVaultLayout<T> {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, KeyringFailure> {
        if let Some(plain) = self.targets.read(service)?
            && plain.user_name == account
        {
            return Ok(Some(plain.secret));
        }
        if let Some(compound) = self.targets.read(&compound_target(service, account))? {
            return Ok(Some(compound.secret));
        }
        let prior = prior_build_target(service, account);
        let Some(stored) = self.targets.read(&prior)? else {
            return Ok(None);
        };
        if self.set(service, account, &stored.secret).is_ok() {
            let _ = self.targets.remove(&prior);
        }
        Ok(Some(stored.secret))
    }

    fn set(&self, service: &str, account: &str, secret: &str) -> Result<(), KeyringFailure> {
        if let Some(holder) = self.targets.read(service)? {
            self.targets.write(
                &compound_target(service, &holder.user_name),
                &holder.user_name,
                &holder.secret,
            )?;
        }
        self.targets.write(service, account, secret)?;
        let _ = self.targets.remove(&prior_build_target(service, account));
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), KeyringFailure> {
        let mut deleted = false;
        for target in [service.to_owned(), compound_target(service, account)] {
            if let Some(stored) = self.targets.read(&target)?
                && stored.user_name == account
            {
                self.targets.remove(&target)?;
                deleted = true;
            }
        }
        match self.targets.remove(&prior_build_target(service, account)) {
            Ok(()) => deleted = true,
            Err(KeyringFailure::NoEntry) => {}
            Err(error) => return Err(error),
        }
        if deleted {
            Ok(())
        } else {
            Err(KeyringFailure::NoEntry)
        }
    }
}

#[cfg(windows)]
pub(super) struct NativeTargets;

#[cfg(windows)]
impl NativeTargets {
    fn entry(target: &str) -> Result<keyring_core::Entry, KeyringFailure> {
        if keyring::Entry::store_status().is_err() {
            return Err(KeyringFailure::NoBackend);
        }
        let modifiers = std::collections::HashMap::from([("target", target)]);
        keyring_core::Entry::new_with_modifiers("", "", &modifiers).map_err(super::map_native_error)
    }
}

#[cfg(windows)]
impl CredentialTargets for NativeTargets {
    fn read(&self, target: &str) -> Result<Option<StoredCredential>, KeyringFailure> {
        let entry = Self::entry(target)?;
        let secret = match entry.get_password() {
            Ok(secret) => secret,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(error) => return Err(super::map_native_error(error)),
        };
        let user_name = entry
            .get_attributes()
            .map_err(super::map_native_error)?
            .remove("username")
            .unwrap_or_default();
        Ok(Some(StoredCredential { user_name, secret }))
    }

    fn write(&self, target: &str, user_name: &str, secret: &str) -> Result<(), KeyringFailure> {
        let entry = Self::entry(target)?;
        entry
            .set_password(secret)
            .map_err(super::map_native_error)?;
        entry
            .update_attributes(&std::collections::HashMap::from([("username", user_name)]))
            .map_err(super::map_native_error)
    }

    fn remove(&self, target: &str) -> Result<(), KeyringFailure> {
        Self::entry(target)?
            .delete_credential()
            .map_err(super::map_native_error)
    }
}
