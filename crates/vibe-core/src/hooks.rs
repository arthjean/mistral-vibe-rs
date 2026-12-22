mod config;
mod executor;
mod json;
mod manager;
mod models;

pub(crate) use executor::decode_console;

#[cfg(test)]
mod hooks_tests;

pub use config::{load_hooks_file, load_hooks_file_with, load_hooks_from_fs};
pub use manager::{HooksManager, MAX_RETRIES};
pub use models::{
    DEFAULT_HOOK_TIMEOUT, HookConfig, HookConfigIssue, HookConfigResult, HookEvent,
    HookExecutionResult, HookInvocation, HookProtocol, HookSessionContext, HookSeverity, HookType,
    HookYield, ToolStatus,
};

pub const HOOKS_FILE: &str = "hooks.toml";
