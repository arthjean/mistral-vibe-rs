use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    Ready,
    MissingKey,
    Unauthorized,
    Unavailable,
}

impl AccountStatus {
    pub const ALL: [Self; 4] = [
        Self::Ready,
        Self::MissingKey,
        Self::Unauthorized,
        Self::Unavailable,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountPlanKind {
    Api,
    Chat,
    MistralCode,
}

impl AccountPlanKind {
    pub const ALL: [Self; 3] = [Self::Api, Self::Chat, Self::MistralCode];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountActionKind {
    SwitchApiKey,
    UpgradeToPro,
}

impl AccountActionKind {
    pub const ALL: [Self; 2] = [Self::SwitchApiKey, Self::UpgradeToPro];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSourceKind {
    Server,
    Connector,
}

impl McpSourceKind {
    pub const ALL: [Self; 2] = [Self::Server, Self::Connector];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSourceStatus {
    Disabled,
    Connected,
    Enabled,
    NeedsAuth,
    NeedsSetup,
    Unavailable,
}

impl McpSourceStatus {
    pub const ALL: [Self; 6] = [
        Self::Disabled,
        Self::Connected,
        Self::Enabled,
        Self::NeedsAuth,
        Self::NeedsSetup,
        Self::Unavailable,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Connected => "connected",
            Self::Enabled => "enabled",
            Self::NeedsAuth => "needs_auth",
            Self::NeedsSetup => "needs_setup",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSafety {
    Safe,
    Neutral,
    Destructive,
    Smart,
    Yolo,
}

impl AgentSafety {
    pub const ALL: [Self; 5] = [
        Self::Safe,
        Self::Neutral,
        Self::Destructive,
        Self::Smart,
        Self::Yolo,
    ];

    #[must_use]
    pub fn parse(declared: &str) -> Self {
        match declared {
            "safe" => Self::Safe,
            "destructive" => Self::Destructive,
            "smart" => Self::Smart,
            "yolo" => Self::Yolo,
            _ => Self::Neutral,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMutationStatus {
    Applied,
    Pending,
}

impl RuntimeMutationStatus {
    pub const ALL: [Self; 2] = [Self::Applied, Self::Pending];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Normal,
    Ephemeral,
}

impl SessionKind {
    pub const ALL: [Self; 2] = [Self::Normal, Self::Ephemeral];
}
