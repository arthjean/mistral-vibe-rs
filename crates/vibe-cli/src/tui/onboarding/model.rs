use std::fmt::Write as _;

use toml::{Table, Value};
use vibe_core::auth::{
    PersistOutcome, ProviderCredentialsRequest, ProviderCredentialsResult, SignInErrorCode,
    SignInStatus,
};

use super::context::{self, ApiBaseFeedback, DomainFeedback, FeedbackLine, OnboardingContext};
use crate::tui::themes::sorted_theme_names;

mod credentials;
mod custom_domain;

pub const SUCCESS_EXIT_DELAY_SECONDS: f64 = 2.0;

pub const SIGN_IN_URL_HELP_DELAY_SECONDS: f64 = 4.0;

pub const SIGN_IN_STEP_NAMES: [&str; 3] = ["OPEN", "CONFIRM", "FINISH"];

pub const THEME_VISIBLE_NEIGHBORS: usize = 3;

pub const THEME_FADE_CLASSES: [&str; 3] = ["fade-1", "fade-2", "fade-3"];

pub const GRADIENT_COLORS: [&str; 10] = [
    "#ff6b00", "#ff7b00", "#ff8c00", "#ff9d00", "#ffae00", "#ffbf00", "#ffae00", "#ff9d00",
    "#ff8c00", "#ff7b00",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScreenId {
    ApiKey,
    AuthMethod,
    BrowserSignIn,
    CustomDomain,
    SignInTarget,
    ThemeSelection,
    Welcome,
}

impl ScreenId {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::AuthMethod => "auth_method",
            Self::BrowserSignIn => "browser_sign_in",
            Self::CustomDomain => "custom_domain",
            Self::SignInTarget => "sign_in_target",
            Self::ThemeSelection => "theme_selection",
            Self::Welcome => "welcome",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardingOutcome {
    Cancelled,
    Completed,
    EnvVarError { detail: String },
    SaveError { detail: String },
    ProviderConfigError { detail: String },
}

impl OnboardingOutcome {
    #[must_use]
    pub fn as_reference_value(&self) -> Option<String> {
        match self {
            Self::Cancelled => None,
            Self::Completed => Some("completed".to_owned()),
            Self::EnvVarError { detail } => Some(format!("env_var_error:{detail}")),
            Self::SaveError { detail } => Some(format!("save_error:{detail}")),
            Self::ProviderConfigError { detail } => Some(format!("provider_config_error:{detail}")),
        }
    }
}

pub trait OnboardingPorts {
    fn persist_api_key(
        &mut self,
        env_key: &str,
        provider: &Table,
        api_key: &str,
        custom_domain: bool,
    ) -> PersistOutcome;

    fn persist_provider_credentials(
        &mut self,
        request: &ProviderCredentialsRequest,
    ) -> ProviderCredentialsResult;

    fn resolve_tenant_domains(
        &mut self,
        provider: Table,
        console_base_url: &str,
        api_key: &str,
        vibe_base_url: &str,
    ) -> (Table, String);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPress {
    Enter,
    Escape,
    CtrlC,
    Up,
    Down,
    Backspace,
    Tab,
    BackTab,
    Char(char),
}

#[derive(Debug, Clone)]
pub enum ModelEvent {
    Key(KeyPress),
    WelcomeTypingFinished,
    SignInStarted {
        attempt: u64,
        sign_in_url: String,
    },
    SignInStatus {
        attempt: u64,
        status: SignInStatus,
    },
    SignInFailed {
        attempt: u64,
        code: Option<SignInErrorCode>,
        message: String,
    },
    SignInCompleted {
        attempt: u64,
        api_key: String,
    },
    UrlHelpElapsed {
        attempt: u64,
    },
    SuccessDelayElapsed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEffect {
    StartSignIn { attempt: u64 },
    CancelSignIn,
    CopyUrl { url: String },
    ScheduleUrlHelp { attempt: u64 },
    ScheduleSuccessExit,
    Exit(OnboardingOutcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInVariant {
    Pending,
    Error,
    Success,
}

impl SignInVariant {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Error => "error",
            Self::Success => "success",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInViewState {
    pub step: usize,
    pub message: String,
    pub variant: SignInVariant,
    pub running: bool,
    pub sign_in_url: Option<String>,
    pub show_url_help: bool,
    pub reveal_url: bool,
}

impl SignInViewState {
    fn initial() -> Self {
        Self {
            step: 0,
            message: "Preparing the sign-in...".to_owned(),
            variant: SignInVariant::Pending,
            running: false,
            sign_in_url: None,
            show_url_help: false,
            reveal_url: false,
        }
    }
}

const TARGET_MISTRAL: usize = 0;
const TARGET_OTHER: usize = 1;

const METHOD_BROWSER: usize = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainInput {
    Domain,
    ApiBase,
}

impl DomainInput {
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::ApiBase => "api-base",
        }
    }

    const fn other(self) -> Self {
        match self {
            Self::Domain => Self::ApiBase,
            Self::ApiBase => Self::Domain,
        }
    }
}

pub struct OnboardingModel {
    context: OnboardingContext,
    provider: Table,
    supports_browser: bool,
    screen: ScreenId,
    outcome: Option<OnboardingOutcome>,
    typing_done: bool,
    themes: Vec<&'static str>,
    theme_index: usize,
    method_index: usize,
    target_index: usize,
    override_armed: bool,
    domain_focus: DomainInput,
    domain_value: String,
    api_base_value: String,
    domain_box: Option<DomainFeedback>,
    api_base_box: Option<ApiBaseFeedback>,
    feedback_line: Option<FeedbackLine>,
    suppress_domain_feedback: bool,
    suppress_api_base_feedback: bool,
    console_base_url: String,
    vibe_base_url: String,
    key_value: String,
    key_feedback: Option<bool>,
    attempt_number: u64,
    active_attempt: Option<u64>,
    sign_in: SignInViewState,
}

impl OnboardingModel {
    #[must_use]
    pub fn new(context: OnboardingContext) -> Self {
        let themes = sorted_theme_names();
        let theme_index = themes
            .iter()
            .position(|name| *name == context.theme)
            .unwrap_or(0);
        Self {
            provider: context.provider.clone(),
            supports_browser: context.supports_browser_sign_in(),
            console_base_url: context.console_base_url.clone(),
            vibe_base_url: context.vibe_base_url.clone(),
            context,
            screen: ScreenId::Welcome,
            outcome: None,
            typing_done: false,
            themes,
            theme_index,
            method_index: METHOD_BROWSER,
            target_index: TARGET_MISTRAL,
            override_armed: false,
            domain_focus: DomainInput::Domain,
            domain_value: String::new(),
            api_base_value: String::new(),
            domain_box: None,
            api_base_box: None,
            feedback_line: None,
            suppress_domain_feedback: false,
            suppress_api_base_feedback: false,
            key_value: String::new(),
            key_feedback: None,
            attempt_number: 0,
            active_attempt: None,
            sign_in: SignInViewState::initial(),
        }
    }

    #[must_use]
    pub fn installed_screens(&self) -> Vec<&'static str> {
        if self.supports_browser {
            vec![
                ScreenId::ApiKey,
                ScreenId::AuthMethod,
                ScreenId::BrowserSignIn,
                ScreenId::CustomDomain,
                ScreenId::SignInTarget,
                ScreenId::ThemeSelection,
                ScreenId::Welcome,
            ]
        } else {
            vec![
                ScreenId::ApiKey,
                ScreenId::ThemeSelection,
                ScreenId::Welcome,
            ]
        }
        .into_iter()
        .map(ScreenId::name)
        .collect()
    }

    #[must_use]
    pub const fn current_screen(&self) -> ScreenId {
        self.screen
    }

    #[must_use]
    pub const fn outcome(&self) -> Option<&OnboardingOutcome> {
        self.outcome.as_ref()
    }

    #[must_use]
    pub fn selected_theme(&self) -> &'static str {
        self.themes[self.theme_index % self.themes.len()]
    }

    #[must_use]
    pub fn themes(&self) -> &[&'static str] {
        &self.themes
    }

    #[must_use]
    pub fn theme_at_offset(&self, offset: isize) -> &'static str {
        let length = self.themes.len() as isize;
        let index = (self.theme_index as isize + offset).rem_euclid(length);
        self.themes[index as usize]
    }

    #[must_use]
    pub const fn focus(&self) -> Option<(&'static str, &'static str)> {
        match self.screen {
            ScreenId::CustomDomain => Some(("domain", "Input")),
            ScreenId::ApiKey => Some(("key", "Input")),
            _ => None,
        }
    }

    #[must_use]
    pub const fn key_masked(&self) -> bool {
        true
    }

    #[must_use]
    pub fn key_value_len(&self) -> usize {
        self.key_value.chars().count()
    }

    #[must_use]
    pub const fn key_feedback(&self) -> Option<bool> {
        self.key_feedback
    }

    #[must_use]
    pub const fn provider(&self) -> &Table {
        &self.provider
    }

    #[must_use]
    pub const fn initial_provider(&self) -> &Table {
        &self.context.provider
    }

    #[must_use]
    pub fn vibe_base_url(&self) -> &str {
        &self.context.vibe_base_url
    }

    #[must_use]
    pub fn working_console_base_url(&self) -> &str {
        &self.console_base_url
    }

    #[must_use]
    pub fn working_vibe_base_url(&self) -> &str {
        &self.vibe_base_url
    }

    #[must_use]
    pub const fn supports_browser_sign_in(&self) -> bool {
        self.supports_browser
    }

    #[must_use]
    pub const fn typing_done(&self) -> bool {
        self.typing_done
    }

    #[must_use]
    pub const fn method_selection(&self) -> usize {
        self.method_index
    }

    #[must_use]
    pub const fn target_selection(&self) -> usize {
        self.target_index
    }

    #[must_use]
    pub const fn override_armed(&self) -> bool {
        self.override_armed
    }

    #[must_use]
    pub fn domain_value(&self) -> &str {
        &self.domain_value
    }

    #[must_use]
    pub fn api_base_value(&self) -> &str {
        &self.api_base_value
    }

    #[must_use]
    pub const fn domain_focus(&self) -> DomainInput {
        self.domain_focus
    }

    #[must_use]
    pub const fn domain_feedback(&self) -> Option<DomainFeedback> {
        self.domain_box
    }

    #[must_use]
    pub const fn api_base_feedback(&self) -> Option<ApiBaseFeedback> {
        self.api_base_box
    }

    #[must_use]
    pub const fn feedback_line(&self) -> Option<FeedbackLine> {
        self.feedback_line
    }

    #[must_use]
    pub const fn sign_in_view(&self) -> &SignInViewState {
        &self.sign_in
    }

    #[must_use]
    pub fn provider_allows_origin_rewrite(&self) -> bool {
        vibe_core::auth::allows_origin_rewrite(&self.provider)
    }

    #[must_use]
    pub fn provider_browser_auth(&self) -> (Option<&str>, Option<&str>) {
        let field = |key: &str| {
            self.provider
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        };
        (
            field("browser_auth_base_url"),
            field("browser_auth_api_base_url"),
        )
    }

    pub fn handle(
        &mut self,
        event: ModelEvent,
        ports: &mut dyn OnboardingPorts,
    ) -> Vec<ModelEffect> {
        if self.outcome.is_some() {
            return Vec::new();
        }
        match event {
            ModelEvent::Key(key) => self.handle_key(key, ports),
            ModelEvent::WelcomeTypingFinished => {
                self.typing_done = true;
                Vec::new()
            }
            ModelEvent::SignInStarted {
                attempt,
                sign_in_url,
            } => {
                if !self.attempt_active(attempt) {
                    return Vec::new();
                }
                self.sign_in.sign_in_url = Some(sign_in_url);
                self.sign_in.show_url_help = false;
                self.sign_in.reveal_url = false;
                vec![ModelEffect::ScheduleUrlHelp { attempt }]
            }
            ModelEvent::SignInStatus { attempt, status } => {
                if self.attempt_active(attempt) {
                    self.apply_sign_in_status(status);
                }
                Vec::new()
            }
            ModelEvent::SignInFailed {
                attempt,
                code,
                message,
            } => {
                if !self.attempt_active(attempt) {
                    return Vec::new();
                }
                self.active_attempt = None;
                self.sign_in.variant = SignInVariant::Error;
                self.sign_in.running = false;
                self.sign_in.message = if code == Some(SignInErrorCode::PollFailed) {
                    "The sign-in could not be confirmed. Retry when you are ready.".to_owned()
                } else {
                    message
                };
                self.sign_in.show_url_help = self.sign_in.sign_in_url.is_some();
                self.sign_in.reveal_url = false;
                Vec::new()
            }
            ModelEvent::SignInCompleted { attempt, api_key } => {
                if !self.attempt_active(attempt) {
                    return Vec::new();
                }
                let outcome = self.persist_credentials(&api_key, ports);
                if outcome != OnboardingOutcome::Completed {
                    self.active_attempt = None;
                    return self.exit_with(outcome);
                }
                self.sign_in.step = 2;
                self.sign_in.message = "Signed in.".to_owned();
                self.sign_in.variant = SignInVariant::Success;
                self.sign_in.running = true;
                self.sign_in.show_url_help = false;
                self.sign_in.reveal_url = false;
                vec![ModelEffect::ScheduleSuccessExit]
            }
            ModelEvent::UrlHelpElapsed { attempt } => {
                if self.attempt_active(attempt) && self.sign_in.sign_in_url.is_some() {
                    self.sign_in.show_url_help = true;
                }
                Vec::new()
            }
            ModelEvent::SuccessDelayElapsed => {
                if self.screen == ScreenId::BrowserSignIn
                    && self.sign_in.variant == SignInVariant::Success
                {
                    self.active_attempt = None;
                    self.exit_with(OnboardingOutcome::Completed)
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyPress, ports: &mut dyn OnboardingPorts) -> Vec<ModelEffect> {
        match self.screen {
            ScreenId::Welcome => match key {
                KeyPress::Enter if self.typing_done => self.switch(ScreenId::ThemeSelection),
                KeyPress::Escape | KeyPress::CtrlC => self.cancel(),
                _ => Vec::new(),
            },
            ScreenId::ThemeSelection => match key {
                KeyPress::Up => {
                    self.theme_index =
                        (self.theme_index + self.themes.len() - 1) % self.themes.len();
                    Vec::new()
                }
                KeyPress::Down => {
                    self.theme_index = (self.theme_index + 1) % self.themes.len();
                    Vec::new()
                }
                KeyPress::Enter => {
                    let next = if self.supports_browser {
                        ScreenId::AuthMethod
                    } else {
                        ScreenId::ApiKey
                    };
                    self.switch(next)
                }
                KeyPress::Escape | KeyPress::CtrlC => self.cancel(),
                _ => Vec::new(),
            },
            ScreenId::AuthMethod => match key {
                KeyPress::Up | KeyPress::Down => {
                    self.method_index = (self.method_index + 1) % 2;
                    Vec::new()
                }
                KeyPress::Enter => {
                    if self.method_index == METHOD_BROWSER {
                        self.switch(ScreenId::SignInTarget)
                    } else {
                        self.switch(ScreenId::ApiKey)
                    }
                }
                KeyPress::Escape | KeyPress::CtrlC => self.cancel(),
                _ => Vec::new(),
            },
            ScreenId::SignInTarget => match key {
                KeyPress::Up | KeyPress::Down => {
                    self.override_armed = false;
                    self.target_index = (self.target_index + 1) % 2;
                    Vec::new()
                }
                KeyPress::Enter => self.select_sign_in_target(),
                KeyPress::Escape => self.switch(ScreenId::AuthMethod),
                KeyPress::CtrlC => self.cancel(),
                _ => Vec::new(),
            },
            ScreenId::CustomDomain => match key {
                KeyPress::Char(character) => {
                    let input = self.domain_focus;
                    self.input_value_mut(input).push(character);
                    self.input_changed(input);
                    Vec::new()
                }
                KeyPress::Backspace => {
                    let input = self.domain_focus;
                    if self.input_value_mut(input).pop().is_some() {
                        self.input_changed(input);
                    }
                    Vec::new()
                }
                KeyPress::Tab | KeyPress::BackTab => {
                    self.domain_focus = self.domain_focus.other();
                    Vec::new()
                }
                KeyPress::Enter => self.submit_domain(),
                KeyPress::Escape => self.switch(ScreenId::SignInTarget),
                KeyPress::CtrlC => self.cancel(),
                _ => Vec::new(),
            },
            ScreenId::BrowserSignIn => match key {
                KeyPress::Char('r') => {
                    if self.sign_in.running {
                        Vec::new()
                    } else {
                        self.start_attempt()
                    }
                }
                KeyPress::Char('m') => {
                    if self.sign_in.variant == SignInVariant::Success {
                        return Vec::new();
                    }
                    let mut effects = self.cancel_attempt();
                    effects.extend(self.switch(ScreenId::ApiKey));
                    effects
                }
                KeyPress::Char('c') => {
                    if self.sign_in.variant == SignInVariant::Success {
                        return Vec::new();
                    }
                    let Some(url) = self.sign_in.sign_in_url.clone() else {
                        return Vec::new();
                    };
                    self.sign_in.show_url_help = true;
                    self.sign_in.reveal_url = true;
                    vec![ModelEffect::CopyUrl { url }]
                }
                KeyPress::Escape | KeyPress::CtrlC => {
                    if self.sign_in.variant == SignInVariant::Success {
                        return Vec::new();
                    }
                    let mut effects = self.cancel_attempt();
                    effects.extend(self.cancel());
                    effects
                }
                _ => Vec::new(),
            },
            ScreenId::ApiKey => match key {
                KeyPress::Char(character) => {
                    self.key_value.push(character);
                    self.key_feedback = Some(!self.key_value.is_empty());
                    Vec::new()
                }
                KeyPress::Backspace => {
                    self.key_value.pop();
                    self.key_feedback = Some(!self.key_value.is_empty());
                    Vec::new()
                }
                KeyPress::Enter => {
                    if self.key_value.is_empty() {
                        self.key_feedback = Some(false);
                        return Vec::new();
                    }
                    let key = self.key_value.clone();
                    let outcome = self.persist_credentials(&key, ports);
                    self.exit_with(outcome)
                }
                KeyPress::Escape | KeyPress::CtrlC => self.cancel(),
                _ => Vec::new(),
            },
        }
    }

    #[must_use]
    pub fn configured_override_target(&self) -> Option<String> {
        context::configured_custom_domain(&self.context.provider)
            .map(str::to_owned)
            .or_else(|| context::configured_custom_api_base(&self.context.provider))
    }

    fn select_sign_in_target(&mut self) -> Vec<ModelEffect> {
        if self.target_index == TARGET_OTHER {
            self.override_armed = false;
            return self.switch(ScreenId::CustomDomain);
        }
        if self.configured_override_target().is_some() && !self.override_armed {
            self.override_armed = true;
            return Vec::new();
        }
        self.apply_mistral_default_domain();
        self.switch(ScreenId::BrowserSignIn)
    }

    fn apply_sign_in_status(&mut self, status: SignInStatus) {
        let (step, message) = match status {
            SignInStatus::OpeningBrowser => (0, "Launching your browser..."),
            SignInStatus::WaitingForBrowserSignIn => (1, "Waiting while you sign in..."),
            SignInStatus::Exchanging | SignInStatus::Completed => (2, "Wrapping up..."),
        };
        self.sign_in.step = step;
        self.sign_in.message = message.to_owned();
        self.sign_in.variant = SignInVariant::Pending;
        self.sign_in.running = true;
    }

    fn switch(&mut self, to: ScreenId) -> Vec<ModelEffect> {
        self.screen = to;
        match to {
            ScreenId::SignInTarget => {
                self.override_armed = false;
                Vec::new()
            }
            ScreenId::CustomDomain => {
                self.reset_custom_domain();
                Vec::new()
            }
            ScreenId::BrowserSignIn => self.start_attempt(),
            _ => Vec::new(),
        }
    }

    fn start_attempt(&mut self) -> Vec<ModelEffect> {
        self.attempt_number += 1;
        self.active_attempt = Some(self.attempt_number);
        self.sign_in = SignInViewState {
            running: true,
            ..SignInViewState::initial()
        };
        vec![ModelEffect::StartSignIn {
            attempt: self.attempt_number,
        }]
    }

    fn cancel_attempt(&mut self) -> Vec<ModelEffect> {
        self.active_attempt = None;
        self.sign_in.running = false;
        vec![ModelEffect::CancelSignIn]
    }

    fn cancel(&mut self) -> Vec<ModelEffect> {
        self.exit_with(OnboardingOutcome::Cancelled)
    }

    fn exit_with(&mut self, outcome: OnboardingOutcome) -> Vec<ModelEffect> {
        self.outcome = Some(outcome.clone());
        vec![ModelEffect::Exit(outcome)]
    }

    fn attempt_active(&self, attempt: u64) -> bool {
        self.active_attempt == Some(attempt) && self.sign_in.running
    }
}

#[must_use]
pub fn gradient_color(character_index: usize, offset: usize) -> &'static str {
    GRADIENT_COLORS[(character_index + offset) % GRADIENT_COLORS.len()]
}

#[must_use]
pub fn theme_fade_class(offset: isize) -> Option<&'static str> {
    if offset == 0 {
        return None;
    }
    let distance = (offset.unsigned_abs() - 1).min(THEME_FADE_CLASSES.len() - 1);
    Some(THEME_FADE_CLASSES[distance])
}

#[must_use]
pub fn theme_preview_height(height: u16) -> u16 {
    height.saturating_sub(17).max(7)
}

#[must_use]
pub fn masked(length: usize) -> String {
    let mut masked = String::new();
    for _ in 0..length {
        let _ = write!(masked, "\u{2022}");
    }
    masked
}
