use super::{ProjectPicker, ProjectSelectionSource, TelemetryRecord};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeleportFailureStage {
    NoHistory,
    Ineligible,
    ContextSummary,
    GitCheck,
    Push,
    WorkflowStart,
    Cancelled,
}

impl TeleportFailureStage {
    pub const ALL: [Self; 7] = [
        Self::NoHistory,
        Self::Ineligible,
        Self::ContextSummary,
        Self::GitCheck,
        Self::Push,
        Self::WorkflowStart,
        Self::Cancelled,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoHistory => "no_history",
            Self::Ineligible => "ineligible",
            Self::ContextSummary => "context_summary",
            Self::GitCheck => "git_check",
            Self::Push => "push",
            Self::WorkflowStart => "workflow_start",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TeleportContextSummaryStatus {
    #[default]
    Skipped,
    Generated,
    Failed,
}

impl TeleportContextSummaryStatus {
    pub const ALL: [Self; 3] = [Self::Skipped, Self::Generated, Self::Failed];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Generated => "generated",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeleportCompleted {
    pub push_required: bool,
    pub nb_session_messages: u64,
    pub context_summary: TeleportContextSummaryStatus,
    pub context_summary_chars: Option<u64>,
    pub picker: Option<ProjectPicker>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeleportFailed {
    pub stage: TeleportFailureStage,
    pub error_class: String,
    pub push_required: bool,
    pub nb_session_messages: u64,
    pub context_summary: TeleportContextSummaryStatus,
    pub context_summary_chars: Option<u64>,
    pub failure_kind: Option<String>,
    pub http_status_code: Option<u64>,
    pub picker: Option<ProjectPicker>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeleportTracker {
    nb_session_messages: u64,
    stage: TeleportFailureStage,
    picker: Option<ProjectPicker>,
    push_required: bool,
    success: bool,
    error_class: Option<String>,
    failure_kind: Option<String>,
    http_status_code: Option<u64>,
    context_summary: TeleportContextSummaryStatus,
    context_summary_chars: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeleportProgress {
    SummarizingContext,
    CheckingGit,
    PushRequired,
    Pushing,
    StartingWorkflow,
    Complete,
}

impl TeleportTracker {
    #[must_use]
    pub fn new(
        nb_session_messages: u64,
        stage: TeleportFailureStage,
        picker: Option<ProjectPicker>,
    ) -> Self {
        Self {
            nb_session_messages,
            stage,
            picker,
            push_required: false,
            success: false,
            error_class: None,
            failure_kind: None,
            http_status_code: None,
            context_summary: TeleportContextSummaryStatus::Skipped,
            context_summary_chars: None,
        }
    }

    pub fn record_progress(&mut self, progress: TeleportProgress) {
        match progress {
            TeleportProgress::SummarizingContext => {
                self.stage = TeleportFailureStage::ContextSummary;
            }
            TeleportProgress::CheckingGit => self.stage = TeleportFailureStage::GitCheck,
            TeleportProgress::PushRequired => {
                self.push_required = true;
                self.stage = TeleportFailureStage::Cancelled;
            }
            TeleportProgress::Pushing => self.stage = TeleportFailureStage::Push,
            TeleportProgress::StartingWorkflow => {
                self.stage = TeleportFailureStage::WorkflowStart;
            }
            TeleportProgress::Complete => self.success = true,
        }
    }

    pub fn record_service_error(
        &mut self,
        error_class: impl Into<String>,
        failure_kind: Option<String>,
        http_status_code: Option<u64>,
    ) {
        self.error_class = Some(error_class.into());
        self.failure_kind = failure_kind;
        self.http_status_code = http_status_code;
        if let Some(picker) = self.picker.as_mut()
            && picker.selection_source == Some(ProjectSelectionSource::SavedLink)
            && matches!(http_status_code, Some(403 | 404))
        {
            picker.saved_project_link_cleared = Some(true);
        }
    }

    pub fn record_context_summary_generated(&mut self, chars: u64) {
        self.context_summary = TeleportContextSummaryStatus::Generated;
        self.context_summary_chars = Some(chars);
    }

    pub fn record_context_summary_failed(&mut self) {
        self.context_summary = TeleportContextSummaryStatus::Failed;
        self.context_summary_chars = None;
        self.stage = TeleportFailureStage::ContextSummary;
    }

    pub fn record_cancelled(&mut self) {
        self.stage = TeleportFailureStage::Cancelled;
        self.error_class = Some(CANCELLED_ERROR_CLASS.to_owned());
    }

    pub fn record_unexpected_error(&mut self, error_class: impl Into<String>) {
        self.error_class = Some(error_class.into());
    }

    #[must_use]
    pub fn completed(&self) -> TelemetryRecord {
        TelemetryRecord::TeleportCompleted(TeleportCompleted {
            push_required: self.push_required,
            nb_session_messages: self.nb_session_messages,
            context_summary: self.context_summary,
            context_summary_chars: self.context_summary_chars,
            picker: self.picker,
        })
    }

    #[must_use]
    pub fn failed(&self) -> Option<TelemetryRecord> {
        if self.success {
            return None;
        }
        let error_class = self.error_class.clone()?;
        Some(TelemetryRecord::TeleportFailed(TeleportFailed {
            stage: self.stage,
            error_class,
            push_required: self.push_required,
            nb_session_messages: self.nb_session_messages,
            context_summary: self.context_summary,
            context_summary_chars: self.context_summary_chars,
            failure_kind: self.failure_kind.clone(),
            http_status_code: self.http_status_code,
            picker: self.picker,
        }))
    }
}

const CANCELLED_ERROR_CLASS: &str = "CancelledError";

#[must_use]
pub fn teleport_early_failure(
    stage: TeleportFailureStage,
    error_class: impl Into<String>,
    nb_session_messages: u64,
) -> TelemetryRecord {
    TelemetryRecord::TeleportFailed(TeleportFailed {
        stage,
        error_class: error_class.into(),
        push_required: false,
        nb_session_messages,
        context_summary: TeleportContextSummaryStatus::Skipped,
        context_summary_chars: None,
        failure_kind: None,
        http_status_code: None,
        picker: None,
    })
}
