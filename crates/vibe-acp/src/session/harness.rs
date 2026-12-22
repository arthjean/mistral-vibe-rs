use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::task::AbortHandle;
use vibe_app_server::client::{HeadlessService, TurnDriver};
use vibe_app_server::experiments::SessionExperiments;
use vibe_app_server::server::entry_preview;
use vibe_core::events::{NoticeDetail, PublicHistoryEntry};
use vibe_core::sync::lock;

use crate::client_tools::UpdateBarrier;
use crate::protocol::AcpError;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum ActivePhase {
    #[default]
    Idle,
    Reserving,
    Running(String),
}

pub(crate) struct AcpHarness<D>
where
    D: TurnDriver,
{
    pub(crate) service: tokio::sync::Mutex<HeadlessService<D>>,
    pub(crate) session_id: String,
    pub(crate) cwd: String,
    pub(crate) experiments: Option<Arc<SessionExperiments>>,
    active: Mutex<ActivePhase>,
    cancel: tokio::sync::watch::Sender<bool>,
    entries: Mutex<BTreeMap<String, Value>>,
    tasks: Mutex<Vec<AbortHandle>>,
    title: Mutex<DisplayTitle>,
    pub(crate) barrier: UpdateBarrier,
}

#[derive(Debug, Default)]
struct DisplayTitle {
    title: Option<String>,
    preview: Option<String>,
    shown: Option<String>,
}

impl<D> AcpHarness<D>
where
    D: TurnDriver,
{
    pub(crate) fn adopt(
        mut service: HeadlessService<D>,
        session_id: &str,
    ) -> Result<Self, AcpError> {
        let view = service.session(session_id)?;
        Ok(Self {
            service: tokio::sync::Mutex::new(service),
            session_id: session_id.to_owned(),
            cwd: view.working_directory,
            active: Mutex::new(ActivePhase::Idle),
            cancel: tokio::sync::watch::Sender::new(false),
            entries: Mutex::new(BTreeMap::new()),
            barrier: UpdateBarrier::default(),
            tasks: Mutex::new(Vec::new()),
            title: Mutex::new(DisplayTitle::default()),
            experiments: None,
        })
    }

    pub(crate) fn remember_entry(&self, entry: &Value) -> Option<Value> {
        let id = entry.get("id")?.as_str()?;
        let turn = entry
            .get("turnId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        lock(&self.entries).insert(format!("{turn}\u{0}{id}"), entry.clone())
    }

    pub(crate) fn remembered_entry(&self, turn: &str, id: &str) -> Option<Value> {
        lock(&self.entries)
            .get(&format!("{turn}\u{0}{id}"))
            .cloned()
    }

    pub(crate) fn set_display_title(&self, value: &str) {
        let mut title = lock(&self.title);
        title.title = Some(value.to_owned());
        title.shown = Some(value.to_owned());
    }

    pub(crate) fn seed_display_title(&self, session: &Value) {
        let text = |key: &str| {
            session
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned)
        };
        let mut title = lock(&self.title);
        title.title = text("title");
        title.preview = text("preview");
        title.shown = title.title.clone().or_else(|| title.preview.clone());
    }

    pub(crate) fn names(&self) -> (Option<String>, Option<String>) {
        let title = lock(&self.title);
        (title.title.clone(), title.preview.clone())
    }

    pub(crate) fn observe_names(
        &self,
        published_title: Option<&str>,
        published_preview: Option<&str>,
    ) -> Option<String> {
        let mut title = lock(&self.title);
        let text =
            |value: Option<&str>| value.filter(|text| !text.is_empty()).map(ToOwned::to_owned);
        title.title = text(published_title);
        title.preview = text(published_preview);
        let shown = title.title.clone().or_else(|| title.preview.clone());
        if shown == title.shown {
            return None;
        }
        title.shown.clone_from(&shown);
        shown
    }

    pub(crate) fn observe_display_title(&self, entry: &PublicHistoryEntry) -> Option<String> {
        let mut title = lock(&self.title);
        match entry {
            PublicHistoryEntry::Notice {
                detail: NoticeDetail::SessionTitleUpdated { title: named },
                ..
            } => {
                title.title = Some(named.clone()).filter(|text| !text.is_empty());
            }
            _ if title.preview.is_none() => title.preview = Some(entry_preview(entry)?),
            _ => return None,
        }
        let shown = title.title.clone().or_else(|| title.preview.clone());
        if shown == title.shown {
            return None;
        }
        title.shown.clone_from(&shown);
        shown
    }

    pub(crate) fn track(&self, handle: AbortHandle) {
        let mut tasks = lock(&self.tasks);
        tasks.retain(|task| !task.is_finished());
        tasks.push(handle);
    }

    pub(crate) fn abort_tasks(&self) {
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
    }

    pub(crate) fn resolving_experiments(mut self, experiments: Arc<SessionExperiments>) -> Self {
        experiments.start(&self.session_id);
        self.experiments = Some(experiments);
        self
    }

    pub(crate) fn begin(&self, phase: ActivePhase) -> Result<(), AcpError> {
        let mut active = lock(&self.active);
        if *active != ActivePhase::Idle {
            return Err(AcpError::Internal(format!(
                "session `{}` is already running a prompt",
                self.session_id
            )));
        }
        *active = phase;
        self.cancel.send_replace(false);
        Ok(())
    }

    pub(crate) fn set_phase(&self, phase: ActivePhase) {
        *lock(&self.active) = phase;
    }

    pub(crate) fn release(&self) {
        self.set_phase(ActivePhase::Idle);
    }

    pub(crate) fn phase(&self) -> ActivePhase {
        lock(&self.active).clone()
    }

    pub(crate) fn running_turn_id(&self) -> Option<String> {
        match self.phase() {
            ActivePhase::Running(turn_id) => Some(turn_id),
            ActivePhase::Idle | ActivePhase::Reserving => None,
        }
    }

    pub(crate) fn request_cancel(&self) -> ActivePhase {
        let active = lock(&self.active);
        if *active != ActivePhase::Idle {
            self.cancel.send_replace(true);
        }
        active.clone()
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    pub(crate) async fn cancelled(&self) {
        let mut cancelled = self.cancel.subscribe();
        let _ = cancelled.wait_for(|cancelled| *cancelled).await;
    }
}
