pub mod adapters;
pub mod builtin;
pub mod canonical;
pub mod catalog;
pub mod claude;
pub mod codex;
pub mod compatibility;
pub mod content;
pub mod diagnostics;
pub mod drift;
pub mod foreign;
pub mod kimi;
pub mod materialize;
pub mod naming;
pub mod native;
pub mod opencode;
pub mod paths;
pub mod redaction;
pub mod snapshot;
pub mod strict;

#[cfg(test)]
mod plugins_parity_tests;

pub use diagnostics::{PluginConfigIssue, Severity};
pub use native::{PluginDescriptor, PluginResolver, ResolvedPluginSet};
