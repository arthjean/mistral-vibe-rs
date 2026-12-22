use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use super::{
    ExperimentAssignment, ExperimentCensus, LaunchContext, TELEMETRY_CALL_SOURCE,
    TELEMETRY_HOST_KIND, TelemetryBaseMetadata, TelemetryCallType, TelemetryRequestMetadata,
    VERSION, platform_arch, platform_id, platform_version,
};
use crate::sync::lock;

#[derive(Debug, Clone, Default)]
pub struct ExperimentExposures(Arc<Mutex<ExperimentCensus>>);

impl ExperimentExposures {
    fn with<R>(&self, read: impl FnOnce(&mut ExperimentCensus) -> R) -> R {
        read(&mut lock(&self.0))
    }

    pub fn publish(&self, assignments: Vec<ExperimentAssignment>) {
        self.with(|census| census.assignments = assignments);
    }

    pub fn publish_attributes(&self, attributes: Option<Map<String, Value>>) {
        self.with(|census| census.attributes = attributes);
    }

    pub fn publish_user_plan(&self, user_plan: Option<String>) {
        self.with(|census| census.user_plan = user_plan);
    }

    pub fn clear(&self) {
        self.with(|census| *census = ExperimentCensus::default());
    }

    #[must_use]
    pub fn census(&self) -> ExperimentCensus {
        self.with(|census| census.clone())
    }

    #[must_use]
    pub fn resolved(&self) -> BTreeMap<String, String> {
        self.with(|census| census.experiments())
    }
}

impl PartialEq for ExperimentExposures {
    fn eq(&self, other: &Self) -> bool {
        self.census() == other.census()
    }
}

impl Eq for ExperimentExposures {}

#[derive(Debug, Clone, Default)]
pub struct DeclaredLaunch(Arc<Mutex<Option<LaunchContext>>>);

impl DeclaredLaunch {
    pub fn declare(&self, launch: LaunchContext) {
        *lock(&self.0) = Some(launch);
    }

    #[must_use]
    pub fn get(&self) -> Option<LaunchContext> {
        lock(&self.0).clone()
    }
}

impl PartialEq for DeclaredLaunch {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for DeclaredLaunch {}

#[derive(Debug, Clone, Default)]
pub struct SessionParents(Arc<Mutex<BTreeMap<String, Option<String>>>>);

impl SessionParents {
    pub fn bind(&self, session_id: &str, parent_session_id: Option<String>) {
        lock(&self.0).insert(session_id.to_owned(), parent_session_id);
    }

    #[must_use]
    pub fn get(&self, session_id: &str) -> Option<Option<String>> {
        lock(&self.0).get(session_id).cloned()
    }
}

impl SessionParents {
    fn snapshot(&self) -> BTreeMap<String, Option<String>> {
        lock(&self.0).clone()
    }
}

impl PartialEq for SessionParents {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.snapshot() == other.snapshot()
    }
}

impl Eq for SessionParents {}

pub trait SessionReset: Send + Sync {
    fn reset(&self, from_session_id: &str, to_session_id: &str) -> bool;
}

#[derive(Clone, Default)]
pub struct SessionResets(Arc<Mutex<Vec<std::sync::Weak<dyn SessionReset>>>>);

impl SessionResets {
    pub fn register(&self, reset: std::sync::Weak<dyn SessionReset>) {
        let mut resets = lock(&self.0);
        resets.retain(|reset| reset.strong_count() > 0);
        resets.push(reset);
    }

    pub fn reset(&self, from_session_id: &str, to_session_id: &str) -> bool {
        let resets = lock(&self.0)
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .collect::<Vec<_>>();
        resets
            .iter()
            .any(|reset| reset.reset(from_session_id, to_session_id))
    }
}

impl std::fmt::Debug for SessionResets {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SessionResets")
    }
}

impl PartialEq for SessionResets {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for SessionResets {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelemetryContext {
    pub launch: Option<LaunchContext>,
    pub declared_launch: DeclaredLaunch,
    pub parent_session_id: Option<String>,
    pub session_parents: SessionParents,
    pub session_resets: SessionResets,
    pub experiments: ExperimentExposures,
    pub harness_backend: Option<String>,
}

impl TelemetryContext {
    #[must_use]
    pub fn resolved_launch(&self) -> Option<LaunchContext> {
        self.declared_launch.get().or_else(|| self.launch.clone())
    }

    #[must_use]
    pub fn parent_of(&self, session_id: Option<&str>) -> Option<String> {
        session_id
            .and_then(|session_id| self.session_parents.get(session_id))
            .unwrap_or_else(|| self.parent_session_id.clone())
    }

    #[must_use]
    pub fn base_metadata(&self, session_id: Option<&str>) -> TelemetryBaseMetadata {
        let resolved = self.resolved_launch();
        let launch = resolved.as_ref();
        let census = self.experiments.census();
        TelemetryBaseMetadata {
            agent_entrypoint: launch.map(|launch| launch.agent_entrypoint.clone()),
            agent_version: launch.map(|launch| launch.agent_version.clone()),
            client_name: launch.map(|launch| launch.client_name.clone()),
            client_version: launch.map(|launch| launch.client_version.clone()),
            os: Some(platform_id()),
            arch: Some(platform_arch()),
            os_version: platform_version(),
            version: Some(VERSION.to_owned()),
            terminal_emulator: launch.and_then(|launch| launch.terminal_emulator.clone()),
            session_id: session_id.map(ToOwned::to_owned),
            parent_session_id: self.parent_of(session_id),
            experiments: Some(census.experiments()).filter(|map| !map.is_empty()),
            user_plan: census.user_plan(),
            experiment_assignments: Some(census.assignments).filter(|list| !list.is_empty()),
            experiment_attributes: census.attributes.filter(|map| !map.is_empty()),
            harness_backend: self.harness_backend.clone(),
        }
    }

    #[must_use]
    pub fn request_metadata(
        &self,
        session_id: Option<&str>,
        call_type: TelemetryCallType,
        message_id: Option<String>,
    ) -> TelemetryRequestMetadata {
        TelemetryRequestMetadata {
            base: TelemetryBaseMetadata {
                experiments: None,
                experiment_assignments: None,
                experiment_attributes: None,
                harness_backend: None,
                ..self.base_metadata(session_id)
            },
            call_type,
            call_source: TELEMETRY_CALL_SOURCE.to_owned(),
            host_kind: TELEMETRY_HOST_KIND.to_owned(),
            message_id,
        }
    }
}
