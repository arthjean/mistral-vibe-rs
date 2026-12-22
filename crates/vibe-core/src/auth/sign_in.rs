use std::fmt;
use std::future::Future;
use std::io;
use std::process::{Command, Stdio};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::platform::BackgroundCommand as _;
use crate::time::UtcTimestamp;

pub const POLL_INTERVAL_SECONDS: f64 = 3.0;
pub const MAX_CONSECUTIVE_POLL_FAILURES: u32 = 3;
pub const CODE_CHALLENGE_METHOD: &str = "S256";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInErrorCode {
    StartFailed,
    PollFailed,
    UnknownState,
    ExchangeFailed,
    MissingApiKey,
    MissingExchangeToken,
    Expired,
    Denied,
    ProviderError,
    TimedOut,
    OpenBrowserFailed,
}

impl SignInErrorCode {
    pub const ALL: [Self; 11] = [
        Self::StartFailed,
        Self::PollFailed,
        Self::UnknownState,
        Self::ExchangeFailed,
        Self::MissingApiKey,
        Self::MissingExchangeToken,
        Self::Expired,
        Self::Denied,
        Self::ProviderError,
        Self::TimedOut,
        Self::OpenBrowserFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::StartFailed => "start_failed",
            Self::PollFailed => "poll_failed",
            Self::UnknownState => "unknown_state",
            Self::ExchangeFailed => "exchange_failed",
            Self::MissingApiKey => "missing_api_key",
            Self::MissingExchangeToken => "missing_exchange_token",
            Self::Expired => "expired",
            Self::Denied => "denied",
            Self::ProviderError => "provider_error",
            Self::TimedOut => "timed_out",
            Self::OpenBrowserFailed => "open_browser_failed",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::StartFailed => "The browser sign-in could not be started.",
            Self::PollFailed => "The browser sign-in status could not be read.",
            Self::UnknownState => {
                "The browser sign-in reported a state this build does not recognize."
            }
            Self::ExchangeFailed => "The browser sign-in could not be exchanged for an API key.",
            Self::MissingApiKey => "The browser sign-in exchange returned no API key.",
            Self::MissingExchangeToken => {
                "The browser sign-in finished, but setup could not complete it."
            }
            Self::Expired => "The browser sign-in expired before it finished.",
            Self::Denied => "The browser sign-in was refused in the browser.",
            Self::ProviderError => "The browser sign-in failed on the provider's side.",
            Self::TimedOut => "The browser sign-in ran out of time.",
            Self::OpenBrowserFailed => "No browser could be opened for the sign-in.",
        }
    }
}

impl fmt::Display for SignInErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message} [{code}]")]
pub struct SignInError {
    pub code: SignInErrorCode,
    message: String,
}

impl SignInError {
    pub fn new(code: SignInErrorCode) -> Self {
        Self {
            code,
            message: code.message().to_owned(),
        }
    }

    pub fn with_message(code: SignInErrorCode, message: String) -> Self {
        Self { code, message }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl From<SignInErrorCode> for SignInError {
    fn from(code: SignInErrorCode) -> Self {
        Self::new(code)
    }
}

pub fn generate_code_verifier() -> Option<String> {
    let mut bytes = [0u8; 64];
    getrandom::fill(&mut bytes).ok()?;
    Some(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInProcess {
    pub process_id: String,
    pub sign_in_url: String,
    pub poll_url: String,
    pub expires_at: UtcTimestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInPoll {
    pub status: String,
    pub exchange_token: Option<String>,
    pub message: Option<String>,
}

pub trait SignInGateway {
    fn create_process(
        &mut self,
        code_challenge: &str,
    ) -> impl Future<Output = Result<SignInProcess, SignInError>> + Send;

    fn poll(
        &mut self,
        poll_url: &str,
    ) -> impl Future<Output = Result<SignInPoll, SignInError>> + Send;

    fn exchange(
        &mut self,
        process_id: &str,
        exchange_token: &str,
        code_verifier: &str,
    ) -> impl Future<Output = Result<String, SignInError>> + Send;

    fn close(&mut self) -> impl Future<Output = ()> + Send;
}

pub trait SignInRuntime {
    fn now(&mut self) -> UtcTimestamp;

    fn sleep(&mut self, seconds: f64) -> impl Future<Output = ()> + Send;

    fn open_browser(&mut self, url: &str) -> io::Result<bool>;

    fn code_verifier(&mut self) -> Result<String, SignInError> {
        generate_code_verifier().ok_or_else(|| SignInError::new(SignInErrorCode::StartFailed))
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSignInRuntime;

impl SignInRuntime for SystemSignInRuntime {
    fn now(&mut self) -> UtcTimestamp {
        UtcTimestamp::now()
    }

    async fn sleep(&mut self, seconds: f64) {
        if seconds > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
        }
    }

    fn open_browser(&mut self, url: &str) -> io::Result<bool> {
        Ok(open_system_browser(url))
    }
}

pub fn open_system_browser(url: &str) -> bool {
    openable_browser_url(url)
        && browser_launch_candidates()
            .iter()
            .any(|(program, arguments)| launch_detached(program, arguments, url).is_ok())
}

#[must_use]
pub fn openable_browser_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| matches!(parsed.scheme(), "https" | "http"))
}

#[must_use]
pub fn browser_launch_candidates() -> &'static [(&'static str, &'static [&'static str])] {
    if cfg!(target_os = "macos") {
        &[("open", &[])]
    } else if cfg!(windows) {
        &[("rundll32.exe", &["url.dll,FileProtocolHandler"])]
    } else {
        &[("xdg-open", &[]), ("gio", &["open"])]
    }
}

pub(crate) fn launch_detached(program: &str, arguments: &[&str], url: &str) -> io::Result<()> {
    let mut child = Command::new(program)
        .in_background()
        .args(arguments)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let _ = std::thread::Builder::new()
        .name("browser-launch-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInStatus {
    OpeningBrowser,
    WaitingForBrowserSignIn,
    Exchanging,
    Completed,
}

impl SignInStatus {
    pub const ALL: [Self; 4] = [
        Self::OpeningBrowser,
        Self::WaitingForBrowserSignIn,
        Self::Exchanging,
        Self::Completed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpeningBrowser => "opening_browser",
            Self::WaitingForBrowserSignIn => "waiting_for_browser_sign_in",
            Self::Exchanging => "exchanging",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInEvent {
    AttemptStarted {
        sign_in_url: String,
        expires_at: UtcTimestamp,
    },
    StatusChanged(SignInStatus),
}

#[derive(Clone)]
pub struct SignInAttempt {
    pub process_id: String,
    pub sign_in_url: String,
    pub poll_url: String,
    pub expires_at: UtcTimestamp,
    code_verifier: String,
}

impl fmt::Debug for SignInAttempt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SignInAttempt")
            .field("process_id", &self.process_id)
            .field("sign_in_url", &self.sign_in_url)
            .field("poll_url", &self.poll_url)
            .field("expires_at", &self.expires_at)
            .field("code_verifier", &"<redacted>")
            .finish()
    }
}

pub type SignInEventSink<'a> = &'a mut (dyn FnMut(SignInEvent) + Send);

pub struct SignInService<G, R> {
    gateway: G,
    runtime: R,
}

impl<G: SignInGateway, R: SignInRuntime> SignInService<G, R> {
    pub fn new(gateway: G, runtime: R) -> Self {
        Self { gateway, runtime }
    }

    pub async fn close(&mut self) {
        self.gateway.close().await;
    }

    pub fn into_parts(self) -> (G, R) {
        (self.gateway, self.runtime)
    }

    pub async fn start_attempt(&mut self) -> Result<SignInAttempt, SignInError> {
        let verifier = self.runtime.code_verifier()?;
        let challenge = code_challenge(&verifier);
        let process = self.gateway.create_process(&challenge).await?;
        Ok(SignInAttempt {
            process_id: process.process_id,
            sign_in_url: process.sign_in_url,
            poll_url: process.poll_url,
            expires_at: process.expires_at,
            code_verifier: verifier,
        })
    }

    pub async fn complete_attempt(
        &mut self,
        attempt: &SignInAttempt,
    ) -> Result<String, SignInError> {
        self.finish_attempt(attempt, &mut |_| {}).await
    }

    pub async fn authenticate(
        &mut self,
        on_event: SignInEventSink<'_>,
    ) -> Result<String, SignInError> {
        let attempt = self.start_attempt().await?;
        on_event(SignInEvent::AttemptStarted {
            sign_in_url: attempt.sign_in_url.clone(),
            expires_at: attempt.expires_at,
        });
        on_event(SignInEvent::StatusChanged(SignInStatus::OpeningBrowser));
        self.open_browser_or_fail(&attempt.sign_in_url)?;
        self.finish_attempt(&attempt, on_event).await
    }

    async fn finish_attempt(
        &mut self,
        attempt: &SignInAttempt,
        on_event: SignInEventSink<'_>,
    ) -> Result<String, SignInError> {
        on_event(SignInEvent::StatusChanged(
            SignInStatus::WaitingForBrowserSignIn,
        ));
        let exchange_token = self.wait_for_completion(attempt).await?;
        on_event(SignInEvent::StatusChanged(SignInStatus::Exchanging));
        let api_key = self
            .gateway
            .exchange(&attempt.process_id, &exchange_token, &attempt.code_verifier)
            .await?;
        on_event(SignInEvent::StatusChanged(SignInStatus::Completed));
        Ok(api_key)
    }

    async fn wait_for_completion(
        &mut self,
        attempt: &SignInAttempt,
    ) -> Result<String, SignInError> {
        let mut consecutive_poll_failures = 0u32;
        while self.runtime.now() < attempt.expires_at {
            let poll = match self.gateway.poll(&attempt.poll_url).await {
                Ok(poll) => poll,
                Err(error) => {
                    if error.code != SignInErrorCode::PollFailed {
                        return Err(error);
                    }
                    consecutive_poll_failures += 1;
                    if consecutive_poll_failures >= MAX_CONSECUTIVE_POLL_FAILURES {
                        return Err(error);
                    }
                    self.sleep_until_next_poll_or_timeout(attempt.expires_at)
                        .await?;
                    continue;
                }
            };
            consecutive_poll_failures = 0;
            match poll.status.as_str() {
                "pending" => {
                    self.sleep_until_next_poll_or_timeout(attempt.expires_at)
                        .await?;
                }
                "completed" => {
                    return poll
                        .exchange_token
                        .filter(|token| !token.is_empty())
                        .ok_or_else(|| SignInError::new(SignInErrorCode::MissingExchangeToken));
                }
                "expired" => return Err(SignInError::new(SignInErrorCode::Expired)),
                "denied" => return Err(SignInError::new(SignInErrorCode::Denied)),
                "error" => {
                    let message = poll
                        .message
                        .filter(|message| !message.is_empty())
                        .unwrap_or_else(|| SignInErrorCode::ProviderError.message().to_owned());
                    return Err(SignInError::with_message(
                        SignInErrorCode::ProviderError,
                        message,
                    ));
                }
                _ => return Err(SignInError::new(SignInErrorCode::UnknownState)),
            }
        }
        Err(SignInError::new(SignInErrorCode::TimedOut))
    }

    async fn sleep_until_next_poll_or_timeout(
        &mut self,
        expires_at: UtcTimestamp,
    ) -> Result<(), SignInError> {
        let remaining = expires_at.seconds_since(self.runtime.now());
        if remaining <= 0.0 {
            return Err(SignInError::new(SignInErrorCode::TimedOut));
        }
        self.runtime
            .sleep(POLL_INTERVAL_SECONDS.min(remaining))
            .await;
        Ok(())
    }

    fn open_browser_or_fail(&mut self, sign_in_url: &str) -> Result<(), SignInError> {
        match self.runtime.open_browser(sign_in_url) {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(SignInError::new(SignInErrorCode::OpenBrowserFailed)),
        }
    }
}
