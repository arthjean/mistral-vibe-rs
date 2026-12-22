use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use vibe_core::engine::TurnHooks;
use vibe_core::hooks::{HookConfigResult, HooksManager, load_hooks_from_fs};

#[derive(Debug, Clone, Default)]
pub struct SessionHooks {
    config: Arc<HookConfigResult>,
    manager: Option<Arc<HooksManager>>,
}

impl SessionHooks {
    #[must_use]
    pub fn load(files: &[PathBuf], cwd: &Path) -> Self {
        Self::from_config(load_hooks_from_fs(files), cwd)
    }

    #[must_use]
    pub fn from_config(config: HookConfigResult, cwd: &Path) -> Self {
        let manager = (!config.hooks.is_empty())
            .then(|| Arc::new(HooksManager::new(config.hooks.clone(), cwd.to_path_buf())));
        Self {
            config: Arc::new(config),
            manager,
        }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.config.hooks.len()
    }

    #[must_use]
    pub fn issues(&self) -> Vec<Value> {
        self.config
            .issues
            .iter()
            .map(|issue| {
                json!({
                    "file": issue.file.to_string_lossy(),
                    "message": issue.message,
                })
            })
            .collect()
    }

    #[must_use]
    pub fn config(&self) -> &HookConfigResult {
        &self.config
    }

    #[must_use]
    pub fn turn_hooks(
        &self,
        transcript_path: String,
        cwd: String,
        parent_session_id: Option<String>,
    ) -> Option<TurnHooks> {
        self.manager.as_ref().map(|manager| TurnHooks {
            manager: Arc::clone(manager),
            transcript_path,
            cwd,
            parent_session_id,
        })
    }
}

impl PartialEq for SessionHooks {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.config, &other.config) || self.config == other.config
    }
}

impl Eq for SessionHooks {}

#[must_use]
pub fn transcript_path(session_dir: &Path) -> String {
    let directory = vibe_core::platform::canonicalize(session_dir)
        .unwrap_or_else(|_| session_dir.to_path_buf());
    directory
        .join("messages.jsonl")
        .to_string_lossy()
        .into_owned()
}
