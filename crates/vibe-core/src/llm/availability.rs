use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{Map, Value};

use super::error::BackendFailure;
use super::retry::{Clock, NoRetryObserver, SystemClock};
use super::types::Message;
use super::{Backend, BackendContext, Credentials, ModelRequest};
use crate::credential_cache::{read_entries, write_entries};
use crate::observability::{self, LogLevel};
use crate::provider::config::{ApiSettings, ModelConfig, ProviderConfig};
use crate::sync::lock;
use crate::telemetry::TelemetryCallType;

pub const CACHE_FILE: &str = "utility_model_cache.json";
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

const AVAILABLE_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;
const UNAVAILABLE_TTL_SECONDS: i64 = 60 * 60;
const UNDECIDED_RETRY_SECONDS: f64 = 10.0 * 60.0;
const DISK_RECHECK_SECONDS: f64 = 60.0;
const PROBE_PROMPT: &str = "ping";
const PROBE_MAX_TOKENS: u64 = 1;

#[derive(Debug, Clone, Copy)]
struct Entry {
    available: bool,
    stored_at: i64,
}

impl Entry {
    fn fresh(self, now: i64) -> bool {
        let ttl = if self.available {
            AVAILABLE_TTL_SECONDS
        } else {
            UNAVAILABLE_TTL_SECONDS
        };
        self.stored_at > now - ttl
    }

    fn read(value: &Value) -> Option<Self> {
        let Value::Object(fields) = value else {
            return None;
        };
        let Some(Value::Bool(available)) = fields.get("available") else {
            return None;
        };
        let stored_at = match fields.get("stored_at_timestamp")? {
            Value::Bool(flag) => i64::from(*flag),
            Value::Number(number) if !number.is_f64() => number.as_i64()?,
            _ => return None,
        };
        Some(Self {
            available: *available,
            stored_at,
        })
    }
}

#[derive(Default)]
struct State {
    memory: HashMap<String, Entry>,
    absent_until: HashMap<String, f64>,
    retry_after: HashMap<String, f64>,
}

enum CacheFile {
    Ambient,
    At(PathBuf),
}

pub struct ModelAvailability {
    file: CacheFile,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
    asking: tokio::sync::Mutex<()>,
}

impl ModelAvailability {
    #[must_use]
    pub fn new(path: PathBuf, clock: Arc<dyn Clock>) -> Self {
        Self::with_file(CacheFile::At(path), clock)
    }

    fn with_file(file: CacheFile, clock: Arc<dyn Clock>) -> Self {
        Self {
            file,
            clock,
            state: Mutex::new(State::default()),
            asking: tokio::sync::Mutex::new(()),
        }
    }

    #[must_use]
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<ModelAvailability> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::with_file(CacheFile::Ambient, Arc::new(SystemClock::default())))
    }

    #[must_use]
    pub fn cache_path(&self) -> PathBuf {
        match &self.file {
            CacheFile::Ambient => ambient_vibe_home().join(CACHE_FILE),
            CacheFile::At(path) => path.clone(),
        }
    }

    pub fn peek(
        &self,
        provider: &ProviderConfig,
        model: &ModelConfig,
        credentials: &dyn Credentials,
    ) -> Option<bool> {
        let key = cache_key(provider, model, &credential(provider, credentials));
        let now = self.unix_now();
        let mut state = self.lock();
        if let Some(entry) = state
            .memory
            .get(&key)
            .copied()
            .filter(|entry| entry.fresh(now))
        {
            return Some(entry.available);
        }
        state.memory.remove(&key);
        let entry = self.read(&mut state, &key, now)?;
        state.memory.insert(key, entry);
        Some(entry.available)
    }

    pub fn remember(
        &self,
        provider: &ProviderConfig,
        model: &ModelConfig,
        credentials: &dyn Credentials,
        available: bool,
    ) {
        let key = cache_key(provider, model, &credential(provider, credentials));
        let entry = Entry {
            available,
            stored_at: self.unix_now(),
        };
        {
            let mut state = self.lock();
            state.memory.insert(key.clone(), entry);
            state.absent_until.remove(&key);
            state.retry_after.remove(&key);
        }
        self.write_entry(&key, entry);
    }

    pub fn reset(&self) {
        *self.lock() = State::default();
    }

    pub async fn ensure_first_available(
        &self,
        provider: &ProviderConfig,
        models: &[ModelConfig],
        budget: Duration,
        context: &BackendContext,
    ) {
        let credentials = context.credentials.as_ref();
        if self.askable(provider, models, credentials).is_empty() {
            return;
        }
        let _asking = self.asking.lock().await;
        let askable = self.askable(provider, models, credentials);
        if askable.is_empty() {
            return;
        }
        if !provider.api_key_env_var.is_empty()
            && credentials.resolve(&provider.api_key_env_var).is_none()
        {
            return;
        }
        let verdicts = check(provider, &askable, budget, context).await;
        let retry_after = self.clock.monotonic() + UNDECIDED_RETRY_SECONDS;
        for model in &askable {
            match verdicts.get(&model.name) {
                Some(available) => self.remember(provider, model, credentials, *available),
                None => {
                    let key = cache_key(provider, model, &credential(provider, credentials));
                    self.lock().retry_after.insert(key, retry_after);
                }
            }
        }
    }

    fn askable(
        &self,
        provider: &ProviderConfig,
        models: &[ModelConfig],
        credentials: &dyn Credentials,
    ) -> Vec<ModelConfig> {
        let now = self.clock.monotonic();
        let mut askable = Vec::new();
        for model in models {
            let known = self.peek(provider, model, credentials);
            if known == Some(true) {
                break;
            }
            let key = cache_key(provider, model, &credential(provider, credentials));
            let due = self
                .lock()
                .retry_after
                .get(&key)
                .is_none_or(|after| *after <= now);
            if known.is_none() && due {
                askable.push(model.clone());
            }
        }
        askable
    }

    fn read(&self, state: &mut State, key: &str, now: i64) -> Option<Entry> {
        let monotonic = self.clock.monotonic();
        if state
            .absent_until
            .get(key)
            .is_some_and(|until| *until > monotonic)
        {
            return None;
        }
        let entry = read_entries(&self.cache_path())
            .get(key)
            .and_then(Entry::read)
            .filter(|entry| entry.fresh(now));
        if entry.is_none() {
            state
                .absent_until
                .insert(key.to_owned(), monotonic + DISK_RECHECK_SECONDS);
        }
        entry
    }

    fn write_entry(&self, key: &str, entry: Entry) {
        let now = self.unix_now();
        let path = self.cache_path();
        let mut kept: Map<String, Value> = read_entries(&path)
            .into_iter()
            .filter(|(existing, value)| {
                existing != key && Entry::read(value).is_some_and(|entry| entry.fresh(now))
            })
            .collect();
        let mut fields = Map::new();
        fields.insert("available".to_owned(), Value::Bool(entry.available));
        fields.insert(
            "stored_at_timestamp".to_owned(),
            Value::from(entry.stored_at),
        );
        kept.insert(key.to_owned(), Value::Object(fields));
        if !write_entries(&path, "model-probe", kept) {
            observability::log(
                LogLevel::Debug,
                &format!(
                    "Could not save the fast-model verdicts to {}",
                    path.display()
                ),
            );
        }
    }

    fn unix_now(&self) -> i64 {
        self.clock
            .now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
            })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        lock(&self.state)
    }
}

fn ambient_vibe_home() -> PathBuf {
    let working_directory = std::env::current_dir().unwrap_or_default();
    crate::platform::vibe_home_or_local(&working_directory)
}

fn credential(provider: &ProviderConfig, credentials: &dyn Credentials) -> String {
    credentials
        .resolve(&provider.api_key_env_var)
        .map(|(key, _)| key)
        .unwrap_or_default()
}

#[must_use]
pub fn cache_key(provider: &ProviderConfig, model: &ModelConfig, credential: &str) -> String {
    let material = [
        provider.api_base.trim_end_matches('/'),
        provider.backend.label(),
        &model.name,
        &crate::text::sha256_hex(credential.as_bytes()),
    ]
    .join("|");
    let mut key = crate::text::sha256_hex(material.as_bytes());
    key.truncate(32);
    key
}

async fn check(
    provider: &ProviderConfig,
    models: &[ModelConfig],
    budget: Duration,
    context: &BackendContext,
) -> BTreeMap<String, bool> {
    let deadline = Instant::now() + budget;
    let mut verdicts = BTreeMap::new();
    for model in models {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Some(available) = probe(provider, model, remaining, context).await else {
            continue;
        };
        verdicts.insert(model.name.clone(), available);
        if available {
            break;
        }
    }
    verdicts
}

async fn probe(
    provider: &ProviderConfig,
    model: &ModelConfig,
    remaining: Duration,
    context: &BackendContext,
) -> Option<bool> {
    let context = BackendContext {
        api: ApiSettings {
            timeout: remaining,
            retry_max_elapsed_time: Duration::ZERO,
            ..ApiSettings::default()
        },
        ..context.clone()
    };
    let messages = [Message::user(PROBE_PROMPT)];
    let headers = [(
        "user-agent".to_owned(),
        super::call::user_agent(provider.backend),
    )];
    let metadata = probe_metadata();
    let attempt = async {
        let backend = Backend::new(provider.clone(), context).map_err(BackendFailure::Local)?;
        backend
            .complete(
                &ModelRequest {
                    unified: false,
                    model,
                    messages: &messages,
                    temperature: 0.0,
                    tools: None,
                    max_tokens: Some(PROBE_MAX_TOKENS),
                    tool_choice: None,
                    extra_headers: &headers,
                    metadata: Some(&metadata),
                },
                &NoRetryObserver,
            )
            .await
    };
    let status = match tokio::time::timeout(remaining, attempt).await {
        Ok(Ok(_)) => return Some(true),
        Ok(Err(BackendFailure::Backend(error))) => error.status,
        Ok(Err(_)) | Err(_) => None,
    };
    if !is_refusal(status) {
        return None;
    }
    observability::log(
        LogLevel::Info,
        &format!(
            "Provider '{}' refused model '{}' with HTTP {}; background features run on the \
             session model instead.",
            provider.name,
            model.name,
            status.unwrap_or_default()
        ),
    );
    Some(false)
}

fn is_refusal(status: Option<u16>) -> bool {
    status.is_some_and(|status| (400..500).contains(&status) && status != 408 && status != 429)
}

fn probe_metadata() -> Map<String, Value> {
    super::utility::request_metadata(None, None, TelemetryCallType::SecondaryCall)
}
