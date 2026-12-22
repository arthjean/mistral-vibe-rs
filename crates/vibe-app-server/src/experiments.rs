use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use vibe_core::sync::lock;

use vibe_core::config::LayeredConfig;
use vibe_core::experiments::{
    CredentialSource, EvalCache, EvalResponse, ExperimentManager, ExperimentStateSink, PlanSources,
    RemoteEvalClient, hydrate_experiments_from_session, initialize_experiments,
};
use vibe_core::identity::{
    CachedIdentity, IdentityCache, IdentityFuture, IdentityResolver, IdentityResult,
};
use vibe_core::storage::SessionStore;
use vibe_core::telemetry::{ClientTelemetry, ExperimentExposures, LaunchContext};
use vibe_core::whoami::{WhoAmICache, WhoAmIResolver};

use crate::workspace::WorkspaceService;

#[cfg(test)]
mod startup_parity_tests;
#[cfg(test)]
mod tests;

pub type Credentials = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct SessionExperiments {
    config: LayeredConfig,
    store: SessionStore,
    credentials: Credentials,
    identity: Arc<dyn IdentityResolver>,
    whoami: Arc<dyn WhoAmIResolver>,
    account_cache: Option<Arc<WhoAmICache>>,
    manager: tokio::sync::Mutex<ExperimentManager>,
    cache: EvalCache,
    started_cached: bool,
    await_model: AtomicBool,
    exposures: ExperimentExposures,
    launch: Option<LaunchContext>,
    telemetry: Option<Arc<dyn ClientTelemetry>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    admin: Mutex<Option<tokio::task::JoinHandle<()>>>,
    settled: tokio::sync::watch::Sender<bool>,
    created: std::time::Instant,
    workspace: WorkspaceService,
    followed: Mutex<Option<FollowedSession>>,
    this: std::sync::OnceLock<std::sync::Weak<Self>>,
    unified: bool,
}

struct FollowedSession {
    session_id: String,
    working_directory: std::path::PathBuf,
    trust: bool,
}

impl SessionExperiments {
    #[must_use]
    pub fn new(
        service: &WorkspaceService,
        credentials: Credentials,
        launch: Option<LaunchContext>,
        exposures: ExperimentExposures,
    ) -> Self {
        let config = service.layered_config();
        let settings = config
            .load()
            .ok()
            .and_then(|snapshot| {
                snapshot
                    .effective
                    .get("experiments")
                    .and_then(toml::Value::as_table)
                    .cloned()
            })
            .unwrap_or_default();
        let read = |key: &str| {
            settings
                .get(key)
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let client = RemoteEvalClient::from_settings(&read("api_host"), &read("client_key"));
        let cache = EvalCache::new(config.harness_files().vibe_home());
        let mut manager = ExperimentManager::new(client);
        let started_cached =
            apply_cached_variants(&config, &cache, credentials.as_ref(), &mut manager);
        if started_cached {
            exposures.publish(manager.assignments());
        }
        let identity: Arc<dyn IdentityResolver> =
            match CachedIdentity::production(Arc::new(IdentityCache::new())) {
                Some(resolver) => Arc::new(resolver),
                None => Arc::new(NoIdentity),
            };
        let account_cache = Arc::new(WhoAmICache::production(config.harness_files().vibe_home()));
        Self {
            store: service.session_store(),
            config,
            credentials,
            identity,
            whoami: account_cache.clone(),
            account_cache: Some(account_cache),
            manager: tokio::sync::Mutex::new(manager),
            cache,
            started_cached,
            await_model: AtomicBool::new(false),
            exposures,
            launch,
            telemetry: None,
            task: Mutex::new(None),
            admin: Mutex::new(None),
            settled: tokio::sync::watch::channel(false).0,
            created: std::time::Instant::now(),
            workspace: service.clone(),
            followed: Mutex::new(None),
            this: std::sync::OnceLock::new(),
            unified: false,
        }
    }

    #[must_use]
    pub fn on_harness(mut self, use_unified: bool) -> Self {
        self.unified = use_unified;
        self
    }

    #[must_use]
    pub fn reporting_to(mut self, telemetry: Arc<dyn ClientTelemetry>) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    #[must_use]
    pub fn resolving_account_through(mut self, whoami: Arc<dyn WhoAmIResolver>) -> Self {
        self.whoami = whoami;
        self.account_cache = None;
        self
    }

    #[must_use]
    pub fn resolving_identity_through(mut self, identity: Arc<dyn IdentityResolver>) -> Self {
        self.identity = identity;
        self
    }

    pub async fn resolve(&self, session_id: &str) {
        let effective = self
            .config
            .load()
            .map(|snapshot| snapshot.effective)
            .unwrap_or_default();
        let persisted = self.persisted_state(session_id);
        let mut manager = self.manager.lock().await;
        if persisted.is_some()
            && hydrate_experiments_from_session(&effective, &mut manager, persisted)
        {
            self.refresh(&manager);
        }
        let sink = MetadataSink {
            store: self.store.clone(),
            session_id: session_id.to_owned(),
        };
        let sources = PlanSources {
            identity: self.identity.as_ref(),
            whoami: self.whoami.as_ref(),
            harness: vibe_core::telemetry::harness_backend(self.unified),
        };
        let (changed, user_plan) = initialize_experiments(
            &effective,
            self.credentials.as_ref(),
            &mut manager,
            self.launch.as_ref(),
            &sources,
            &sink,
            Some(&self.cache),
        )
        .await;
        self.exposures.publish_user_plan(user_plan);
        self.exposures.publish_attributes(
            manager
                .attributes()
                .and_then(|attributes| serde_json::to_value(attributes).ok())
                .and_then(|value| value.as_object().cloned()),
        );
        self.exposures.publish(manager.assignments());
        if changed && self.await_model.load(Ordering::Acquire) {
            self.refresh(&manager);
        }
    }

    #[must_use]
    pub fn awaits_model(&self) -> bool {
        self.await_model.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn awaiting_model(&self) -> bool {
        self.await_model.load(Ordering::Acquire) && !*self.settled.borrow()
    }

    pub fn start(self: &Arc<Self>, session_id: &str) {
        let mut slot = lock(&self.task);
        if slot.is_some() {
            return;
        }
        let fresh = self.store.metadata(session_id).is_err();
        if fresh && !self.started_cached {
            self.await_model.store(true, Ordering::Release);
            self.config.set_experiment_model_pending(true);
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.settle_lookup();
            return;
        };
        let session = session_id.to_owned();
        let runtime = Arc::clone(self);
        *slot = Some(handle.spawn(async move {
            runtime.resolve(&session).await;
            runtime.settle_lookup();
        }));
        drop(slot);
        if let Some(telemetry) = self.telemetry.clone() {
            let session = session_id.to_owned();
            let runtime = Arc::clone(self);
            *lock(&self.admin) = Some(handle.spawn(async move {
                let result = vibe_core::config::admin::refresh_admin_layer(
                    &runtime.config,
                    runtime.credentials.as_ref(),
                )
                .await;
                if let Some(record) = result.report() {
                    telemetry.record(&record, Some(&session));
                }
            }));
        }
    }

    pub async fn settle(&self) {
        let started = lock(&self.task).is_some();
        if !started {
            return;
        }
        let mut settled = self.settled.subscribe();
        drop(settled.wait_for(|done| *done).await);
    }

    pub fn announce_when_ready(
        self: &Arc<Self>,
        session_id: &str,
        census: vibe_core::telemetry::records::NewSession,
    ) {
        let (Some(telemetry), Ok(handle)) = (
            self.telemetry.clone(),
            tokio::runtime::Handle::try_current(),
        ) else {
            return;
        };
        let session = session_id.to_owned();
        let runtime = Arc::clone(self);
        handle.spawn(async move {
            runtime.settle().await;
            let init_duration_ms =
                u64::try_from(runtime.created.elapsed().as_millis()).unwrap_or(u64::MAX);
            telemetry.record(
                &vibe_core::telemetry::TelemetryRecord::Ready { init_duration_ms },
                Some(&session),
            );
            telemetry.record(
                &vibe_core::telemetry::TelemetryRecord::NewSession(census),
                Some(&session),
            );
        });
    }

    pub async fn apply_account(&self, lookup: &crate::workspace::AccountLookup) {
        use crate::workspace::AccountLookup;
        self.settle().await;
        let census = self.exposures.census();
        let mut attributes = census.attributes;
        match lookup {
            AccountLookup::NoMistralProvider => {
                self.exposures
                    .publish_user_plan(Some(vibe_core::whoami::NO_PLAN_DATA.to_owned()));
                return;
            }
            AccountLookup::Nothing => return,
            AccountLookup::Plan {
                console,
                key,
                result,
            } => {
                if let Some(cache) = &self.account_cache {
                    cache.populate(console, key, result.clone()).await;
                }
                if let Some(attributes) = attributes.as_mut() {
                    let text = |value: Option<&str>| {
                        value.map_or(serde_json::Value::Null, |value| value.into())
                    };
                    for (field, value) in [
                        ("planType", text(Some(result.plan_type.as_str()))),
                        ("planName", text(Some(&result.plan_name))),
                        ("customerId", text(result.customer_id.as_deref())),
                        (
                            "organizationKind",
                            text(result.organization_kind.as_deref()),
                        ),
                    ] {
                        if value.is_null() {
                            attributes.remove(field);
                        } else {
                            attributes.insert(field.to_owned(), value);
                        }
                    }
                }
                self.exposures
                    .publish_user_plan(vibe_core::whoami::derive_user_plan(Some(result)));
            }
            AccountLookup::Unauthorized { key } => {
                if let Some(cache) = &self.account_cache {
                    cache.invalidate(key).await;
                }
                if let Some(attributes) = attributes.as_mut() {
                    for field in ["planType", "planName", "customerId", "organizationKind"] {
                        attributes.remove(field);
                    }
                }
                self.exposures.publish_user_plan(None);
            }
        }
        self.exposures.publish_attributes(attributes);
    }

    pub fn follow_resets(
        self: &Arc<Self>,
        resets: &vibe_core::telemetry::SessionResets,
        session_id: &str,
        working_directory: &std::path::Path,
        trust: bool,
    ) {
        *lock(&self.followed) = Some(FollowedSession {
            session_id: session_id.to_owned(),
            working_directory: working_directory.to_path_buf(),
            trust,
        });
        let _ = self.this.set(Arc::downgrade(self));
        let this: Arc<dyn vibe_core::telemetry::SessionReset> = Arc::clone(self) as _;
        resets.register(Arc::downgrade(&this));
    }

    pub fn report_closed(&self, session_id: &str) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.record(
                &vibe_core::telemetry::TelemetryRecord::SessionClosed,
                Some(session_id),
            );
        }
    }

    pub async fn close(&self) {
        for slot in [&self.task, &self.admin] {
            let task = lock(slot).take();
            if let Some(task) = task {
                task.abort();
                drop(task.await);
            }
        }
        self.settle_lookup();
        self.manager.lock().await.close().await;
    }

    fn settle_lookup(&self) {
        if self.await_model.load(Ordering::Acquire) {
            self.config.set_experiment_model_pending(false);
        }
        self.settled.send_replace(true);
    }

    fn persisted_state(&self, session_id: &str) -> Option<EvalResponse> {
        let metadata = self.store.open(session_id).ok()?.metadata;
        if metadata.experiment_state.is_null() {
            return None;
        }
        serde_json::from_value(metadata.experiment_state).ok()
    }

    fn refresh(&self, manager: &ExperimentManager) {
        sync_variants(&self.config, &manager.config_variants());
        self.exposures.publish(manager.assignments());
    }
}

fn apply_cached_variants(
    config: &LayeredConfig,
    cache: &EvalCache,
    credentials: &CredentialSource,
    manager: &mut ExperimentManager,
) -> bool {
    let Some(cached) = config
        .load()
        .ok()
        .and_then(|snapshot| cache.load(&snapshot.effective, credentials))
    else {
        return false;
    };
    manager.hydrate(cached);
    let variants = manager.config_variants();
    if !variants.is_empty() {
        sync_variants(config, &variants);
    }
    true
}

fn sync_variants(config: &LayeredConfig, variants: &serde_json::Map<String, serde_json::Value>) {
    let directories = config.harness_files().prompts_dirs();
    config.set_experiment_variants(variants, &|prompt_id| {
        vibe_core::system_prompt::load_system_prompt(prompt_id, &directories).is_ok()
    });
    drop(config.load());
}

struct NoIdentity;

impl IdentityResolver for NoIdentity {
    fn resolve<'a>(
        &'a self,
        _base_url: &'a str,
        _api_key: &'a str,
        _timeout: Option<std::time::Duration>,
    ) -> IdentityFuture<'a, Option<IdentityResult>> {
        Box::pin(std::future::ready(None))
    }
}

struct MetadataSink {
    store: SessionStore,
    session_id: String,
}

impl ExperimentStateSink for MetadataSink {
    fn persist(&self, state: &EvalResponse) {
        let Ok(mut metadata) = self
            .store
            .open(&self.session_id)
            .map(|hydrated| hydrated.metadata)
        else {
            return;
        };
        let Ok(value) = serde_json::to_value(state) else {
            return;
        };
        metadata.experiment_state = value;
        drop(self.store.update_metadata(&metadata));
    }
}

impl vibe_core::telemetry::SessionReset for SessionExperiments {
    fn reset(&self, from_session_id: &str, to_session_id: &str) -> bool {
        let (working_directory, trust) = {
            let mut followed = lock(&self.followed);
            let Some(followed) = followed
                .as_mut()
                .filter(|followed| followed.session_id == from_session_id)
            else {
                return false;
            };
            to_session_id.clone_into(&mut followed.session_id);
            (followed.working_directory.clone(), followed.trust)
        };
        let (Some(this), Ok(handle)) = (
            self.this.get().and_then(std::sync::Weak::upgrade),
            tokio::runtime::Handle::try_current(),
        ) else {
            return true;
        };
        let session = to_session_id.to_owned();
        handle.spawn(async move {
            this.settle().await;
            this.resolve(&session).await;
            if let Some(telemetry) = this.telemetry.as_ref() {
                let census = this.workspace.session_census(&working_directory, trust);
                telemetry.record(
                    &vibe_core::telemetry::TelemetryRecord::NewSession(census),
                    Some(&session),
                );
            }
        });
        true
    }
}
