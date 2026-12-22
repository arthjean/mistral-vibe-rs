use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use super::document::{
    fingerprint_optional, migrate_file, patch_target_document, persist_models_as_list,
    read_table_optional, validate_table,
};
use super::effective::require_configured_model;
use super::transaction::{
    ConfigFileLock, ConfigJournal, JournalState, PreparedWrite, cleanup_orphan_sidecars,
    cleanup_prepared, commit_prepared, ensure_private_directory, recover_transaction,
    rollback_prepared, sync_directory, write_journal,
};
use super::{
    ConfigChangeEvent, ConfigError, ConfigMutation, ConfigSnapshot, ConfigTarget, LayeredConfig,
    TRANSACTION_FILE, encode, events, merge, patch, registry, source_of,
};
use crate::redaction::redact_table;
use crate::sync::lock;
use crate::text::sha256_hex;

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigWrite {
    pub target: ConfigTarget,
    pub expected_fingerprint: Option<String>,
    pub mutations: Vec<ConfigMutation>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigPatchOp {
    pub mutation: ConfigMutation,
    pub target: Option<ConfigTarget>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigPatchOutcome {
    pub snapshot: ConfigSnapshot,
    pub failures: Vec<String>,
}

impl LayeredConfig {
    pub fn batch_write(&self, writes: &[ConfigWrite]) -> Result<ConfigSnapshot, ConfigError> {
        if writes.is_empty() {
            return self.load();
        }
        let _guard = lock(&self.transaction_lock);
        ensure_private_directory(&self.paths.vibe_home)?;
        let _file_guard = ConfigFileLock::acquire(&self.paths.vibe_home)?;
        recover_transaction(&self.paths)?;
        cleanup_orphan_sidecars(&self.paths)?;

        let mut targets = BTreeSet::new();
        let mut prepared = Vec::with_capacity(writes.len());
        let mut ephemeral = None;
        for write in writes {
            if !targets.insert(write.target) {
                return Err(ConfigError::DuplicateTarget(write.target));
            }
            if write.target == ConfigTarget::Project && !self.project_writable() {
                return Err(ConfigError::UntrustedProject);
            }
            if let Some(source) = source_of(write.target)
                && !self.sources.contains(&source)
            {
                return Err(ConfigError::PersistenceDisabled(write.target));
            }
            let Some(path) = self.target_path(write.target) else {
                let persisted = self.ephemeral_document();
                if Some(sha256_hex(persisted.to_string().as_bytes())) != write.expected_fingerprint
                {
                    return Err(ConfigError::ConcurrentEdit {
                        target: write.target,
                    });
                }
                let table = patch_target_document(&persisted, &write.mutations)?;
                validate_table(&table)?;
                ephemeral = Some(table);
                continue;
            };
            let actual_fingerprint = fingerprint_optional(&path)?;
            if actual_fingerprint != write.expected_fingerprint {
                return Err(ConfigError::ConcurrentEdit {
                    target: write.target,
                });
            }
            let persisted = read_table_optional(&path)?;
            let mut table = patch_target_document(&persisted, &write.mutations)?;
            validate_table(&table)?;
            persist_models_as_list(&mut table, &merge::persisted_model_order(&persisted));
            let encoded = encode::encode_document(&table);
            prepared.push(PreparedWrite::new(path, encoded.into_bytes())?);
        }

        if prepared.is_empty() {
            if let Some(table) = ephemeral {
                *lock(&self.ephemeral) = table;
            }
            drop(_file_guard);
            drop(_guard);
            return self.load();
        }

        let journal_path = self.paths.vibe_home.join(TRANSACTION_FILE);
        let mut journal = ConfigJournal {
            state: JournalState::Prepared,
            entries: prepared.iter().map(PreparedWrite::journal_entry).collect(),
        };
        write_journal(&journal_path, &journal)?;
        for item in &mut prepared {
            item.cleanup_on_drop = false;
        }

        if let Err(error) = commit_prepared(&prepared) {
            if let Err(rollback) = rollback_prepared(&prepared) {
                return Err(ConfigError::RollbackFailed {
                    commit: error.to_string(),
                    rollback: rollback.to_string(),
                });
            }
            fs::remove_file(&journal_path).map_err(|source| ConfigError::Io {
                path: journal_path.clone(),
                source,
            })?;
            return Err(error);
        }
        journal.state = JournalState::Committed;
        write_journal(&journal_path, &journal)?;
        cleanup_prepared(&prepared)?;
        fs::remove_file(&journal_path).map_err(|source| ConfigError::Io {
            path: journal_path,
            source,
        })?;
        sync_directory(&self.paths.vibe_home)?;
        if let Some(table) = ephemeral {
            *lock(&self.ephemeral) = table;
        }
        drop(_file_guard);
        drop(_guard);
        self.load()
    }

    pub fn migrate_sources(&self) -> Result<Vec<String>, ConfigError> {
        let mut migrated = lock(&self.migrated);
        if *migrated {
            return Ok(lock(&self.migration_warnings).clone());
        }
        *migrated = true;
        let _guard = lock(&self.transaction_lock);
        ensure_private_directory(&self.paths.vibe_home)?;
        let _file_guard = ConfigFileLock::acquire(&self.paths.vibe_home)?;

        let harness = self.harness_files();
        let mut files = Vec::new();
        if harness.persist_allowed() {
            files.push(self.paths.user_config());
        }
        if let Some(path) = harness.trusted_project_config() {
            files.push(path);
        }
        let mut warnings = Vec::new();
        for path in files {
            warnings.extend(migrate_file(&path)?);
        }
        lock(&self.migration_warnings).clone_from(&warnings);
        Ok(warnings)
    }

    pub fn apply_patch(
        &self,
        operations: &[ConfigPatchOp],
        reason: &str,
    ) -> Result<ConfigPatchOutcome, ConfigError> {
        let before = self.load()?;
        if operations.is_empty() {
            return Ok(ConfigPatchOutcome {
                snapshot: before,
                failures: Vec::new(),
            });
        }
        let mutations: Vec<ConfigMutation> = operations
            .iter()
            .map(|operation| operation.mutation.clone())
            .collect();
        let reject = |error: &dyn std::fmt::Display| ConfigError::PatchRejected(error.to_string());
        let simulated =
            patch::apply_all(&before.effective, &mutations).map_err(|error| reject(&error))?;
        validate_table(&simulated).map_err(|error| reject(&error))?;
        registry::validate_field_types(&simulated).map_err(|error| reject(&error))?;
        require_configured_model(&simulated).map_err(|error| reject(&error))?;

        let mut grouped: BTreeMap<ConfigTarget, Vec<ConfigMutation>> = BTreeMap::new();
        for operation in operations {
            let target = operation.target.unwrap_or(before.selected_target);
            if target == ConfigTarget::Project && !self.project_writable() {
                return Err(ConfigError::UntrustedProject);
            }
            grouped
                .entry(target)
                .or_default()
                .push(operation.mutation.clone());
        }

        let target_count = grouped.len();
        let mut failures = Vec::new();
        for (target, mutations) in grouped {
            let write = ConfigWrite {
                target,
                expected_fingerprint: before.fingerprints.get(&target).cloned().flatten(),
                mutations,
            };
            if let Err(error) = self.batch_write(&[write]) {
                failures.push(error.to_string());
            }
        }

        let after = self.load()?;
        let changed_keys = events::changed_keys(
            &serde_json::to_value(&before.effective).map_err(ConfigError::Json)?,
            &serde_json::to_value(&after.effective).map_err(ConfigError::Json)?,
        );
        if failures.len() < target_count && !changed_keys.is_empty() {
            self.events.publish(&ConfigChangeEvent {
                changed_keys,
                before: redact_table(&before.effective),
                after: redact_table(&after.effective),
                reason: reason.to_owned(),
            });
        }
        Ok(ConfigPatchOutcome {
            snapshot: after,
            failures,
        })
    }

    fn target_path(&self, target: ConfigTarget) -> Option<PathBuf> {
        match target {
            ConfigTarget::User => Some(self.paths.user_config()),
            ConfigTarget::Project => Some(self.paths.project_config()),
            ConfigTarget::Ephemeral => None,
        }
    }
}
