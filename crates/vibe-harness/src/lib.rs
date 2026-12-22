#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod catalog;
pub mod code_mode;
pub mod compaction;
mod connector_labels;
pub mod discovery;
pub mod engine;
pub mod gate;
pub mod invocation;
pub mod loops;
pub mod patch;
pub mod processes;
pub mod programmatic;
pub mod prompt;
pub mod reconcile;
pub mod rewind;
pub mod skills;
pub mod smart;
pub mod state;
pub mod store;
pub mod subagents;
pub mod title;
pub mod tool_projection;
pub mod tools;
mod utility_call;
pub mod wire;
