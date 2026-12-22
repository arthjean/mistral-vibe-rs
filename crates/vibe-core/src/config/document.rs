use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use toml::Table;
use url::Url;

use super::{ConfigError, ConfigMutation, MAX_CONFIG_BYTES, merge, migration, patch};
use crate::atomic_file::{FileMode, write_atomically};
use crate::text::sha256_hex;

pub(super) fn read_table_optional(path: &Path) -> Result<Table, ConfigError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Table::new()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let metadata = file.metadata().map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge(path.to_path_buf()));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if contents.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge(path.to_path_buf()));
    }
    contents
        .parse::<Table>()
        .map_err(|source| ConfigError::InvalidToml {
            path: path.to_path_buf(),
            source: Box::new(source),
        })
}

pub(super) fn fingerprint_optional(path: &Path) -> Result<Option<String>, ConfigError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge(path.to_path_buf()));
    }
    Ok(Some(sha256_hex(&bytes)))
}

pub(super) fn patch_target_document(
    persisted: &Table,
    mutations: &[ConfigMutation],
) -> Result<Table, ConfigError> {
    let mut document = persisted.clone();
    if let Some(models) = document.get(merge::MODELS_FIELD) {
        let normalized = merge::normalize_models(models)?;
        document.insert(merge::MODELS_FIELD.to_owned(), normalized);
    }
    Ok(patch::apply_all(&document, mutations)?)
}

pub(super) fn validate_table(table: &Table) -> Result<(), ConfigError> {
    validate_urls(table, &mut Vec::new())
}

pub(super) fn migrate_file(path: &Path) -> Result<Option<String>, ConfigError> {
    let persisted = read_table_optional(path)?;
    if persisted.is_empty() {
        return Ok(None);
    }
    let mut document = persisted.clone();
    if let Some(models) = document.get(merge::MODELS_FIELD) {
        let normalized = merge::normalize_models(models)?;
        document.insert(merge::MODELS_FIELD.to_owned(), normalized);
    }
    if !migration::migrate_document(&mut document) {
        return Ok(None);
    }
    persist_models_as_list(&mut document, &merge::persisted_model_order(&persisted));
    let encoded = super::encode::encode_document(&document);
    match write_atomically(path, "config", encoded.as_bytes(), FileMode::Private) {
        Ok(()) => Ok(None),
        Err(error) => Ok(Some(format!(
            "Configuration migration skipped for `{}`: {}",
            path.display(),
            ConfigError::from(error)
        ))),
    }
}

pub(super) fn persist_models_as_list(table: &mut Table, persisted_order: &[String]) {
    if let Some(models) = table.get(merge::MODELS_FIELD)
        && models.is_table()
    {
        let serialized = merge::serialize_models(models, persisted_order);
        table.insert(merge::MODELS_FIELD.to_owned(), serialized);
    }
}

pub(super) fn validate_urls(table: &Table, path: &mut Vec<String>) -> Result<(), ConfigError> {
    for (key, value) in table {
        path.push(key.clone());
        if is_proxy_key(key)
            && let Some(raw) = value.as_str()
        {
            let parsed = Url::parse(raw).map_err(|_| ConfigError::InvalidSensitiveUrl {
                path: path.join("."),
            })?;
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(ConfigError::SensitiveUrlCredentials {
                    path: path.join("."),
                });
            }
        }
        if let Some(nested) = value.as_table() {
            validate_urls(nested, path)?;
        }
        path.pop();
    }
    Ok(())
}

pub(super) fn is_proxy_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "proxy" | "http_proxy" | "https_proxy" | "proxy_url"
    )
}
