use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientEntrypoint {
    #[default]
    Unknown,
    Cli,
    Desktop,
    Acp,
    Programmatic,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalEmulator {
    #[default]
    Unknown,
    Vscode,
    VscodeInsiders,
    Cursor,
    Jetbrains,
    AppleTerminal,
    Iterm2,
    Wezterm,
    Ghostty,
    Alacritty,
    Kitty,
    Hyper,
    WindowsTerminal,
}

impl TerminalEmulator {
    pub const ALL: [Self; 13] = [
        Self::Vscode,
        Self::VscodeInsiders,
        Self::Cursor,
        Self::Jetbrains,
        Self::AppleTerminal,
        Self::Iterm2,
        Self::Wezterm,
        Self::Ghostty,
        Self::Alacritty,
        Self::Kitty,
        Self::Hyper,
        Self::WindowsTerminal,
        Self::Unknown,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub entrypoint: ClientEntrypoint,
    #[serde(default)]
    pub terminal_emulator: TerminalEmulator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackKind {
    Approval,
    UserInput,
    ConnectorAuth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ClientToolCapability {
    #[serde(rename = "filesystem/read")]
    FilesystemRead,
    #[serde(rename = "filesystem/write")]
    FilesystemWrite,
    #[serde(rename = "terminal")]
    Terminal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ClientCapabilities {
    #[serde(default)]
    pub callback_kinds: Vec<CallbackKind>,
    #[serde(default)]
    pub client_tools: Vec<ClientToolCapability>,
    #[serde(default)]
    pub disabled_notifications: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct InitializeParams {
    pub client_info: ClientInfo,
    #[serde(default)]
    pub capabilities: ClientCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    InProcess,
    Stdio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct InitializeResponse {
    pub server_info: ServerInfo,
}

#[cfg(test)]
mod handshake_tests;
