use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::platform::{Platform, parse_policy_path};
use crate::policy::{
    ApprovalAgent, PermissionContext, PermissionMode, PermissionOutcome, PermissionRequirement,
    PermissionStore, PolicyGuardedTool,
};
use crate::process::ClientToolIo;
use crate::shell::{
    ShellAnalysis, ShellCommandLists, ShellConfig, ShellFlavor, ShellPolicyContext, analyze_shell,
    override_requirements, pager_input_permission,
};
use crate::tools::config::{ShellCommandConfig, ToolConfigResolver};
use crate::tools::{ToolError, ToolHandler, ToolHandlerFuture, ToolInvocation, ToolOutputSink};

use super::command_handler;
use super::host::ShellFamily;
use super::session::SessionShell;
use super::session_info::SessionInfo;

struct ShellCallPolicy {
    flavor: ShellFlavor,
    platform: Platform,
    root: PathBuf,
    scratchpad: Option<PathBuf>,
    config: ToolConfigResolver,
    tool: String,
    overrides: bool,
    policy: PermissionStore,
}

impl ShellCallPolicy {
    fn analysis(&self, arguments: &Value) -> Result<ShellAnalysis, ToolError> {
        let call = ShellCallArguments::read(arguments)?;
        let settings: ShellCommandConfig = self.config.view(&self.tool);
        let overrides = self.overrides.then(|| call.overrides());
        Ok(analyze(
            self.flavor,
            self.platform,
            &self.root,
            &self.policy.workspace_roots(),
            self.scratchpad.clone(),
            &call.command,
            &ShellCommandLists::from_config(&settings),
            overrides,
        ))
    }

    fn context(&self, arguments: &Value) -> Result<PermissionContext, ToolError> {
        let analysis = self.analysis(arguments)?;
        if analysis.requirements.is_empty() {
            return Ok(PermissionContext::deferred());
        }
        Ok(PermissionContext::asking(analysis.requirements))
    }
}

struct ShellPolicyGuard {
    policy: Arc<ShellCallPolicy>,
    guarded: Arc<PolicyGuardedTool>,
    inner: Arc<dyn ToolHandler>,
}

impl ToolHandler for ShellPolicyGuard {
    fn resolve_permission<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
    ) -> Option<crate::tools::PermissionFuture<'a>> {
        Some(Box::pin(async move {
            let analysis = self
                .policy
                .analysis(&invocation.arguments)
                .map_err(|error| crate::policy::PolicyError::Approval(error.to_string()))?;
            match analysis.mode {
                PermissionMode::Always => Ok(PermissionOutcome::Cleared { covered: false }),
                PermissionMode::Ask => match self.guarded.resolve_permission(invocation) {
                    Some(decided) => decided.await,
                    None => Ok(PermissionOutcome::Cleared { covered: false }),
                },
                PermissionMode::Never => Ok(PermissionOutcome::Refused(format!(
                    "the command is refused by the shell policy: {}",
                    analysis.rationale.join("; ")
                ))),
            }
        }))
    }

    fn invoke<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        output: ToolOutputSink,
    ) -> ToolHandlerFuture<'a> {
        Box::pin(async move {
            let analysis = self.policy.analysis(&invocation.arguments)?;
            match analysis.mode {
                PermissionMode::Always => {
                    let approval = self.guarded.allowed_outright();
                    crate::tools::mark_call_started(approval);
                    match self.inner.invoke(invocation, output).await {
                        Ok(mut result) => {
                            result.approval.get_or_insert(approval);
                            Ok(result)
                        }
                        Err(source) => Err(ToolError::Approved {
                            approval,
                            source: Box::new(source),
                        }),
                    }
                }
                PermissionMode::Ask => self.guarded.invoke(invocation, output).await,
                PermissionMode::Never => Err(ToolError::Execution(format!(
                    "the command is refused by the shell policy: {}",
                    analysis.rationale.join("; ")
                ))),
            }
        })
    }
}

pub(super) struct CommandWiring {
    pub(super) family: ShellFamily,
    pub(super) shell: Arc<SessionShell>,
    pub(super) shell_config: ShellConfig,
    pub(super) tool_config: ToolConfigResolver,
    pub(super) working_directory: PathBuf,
    pub(super) platform: Platform,
    pub(super) policy: PermissionStore,
    pub(super) approval: Arc<dyn ApprovalAgent>,
    pub(super) managed: bool,
    pub(super) client_io: Option<ClientToolIo>,
    pub(super) scratchpad: Option<PathBuf>,
}

pub(super) fn guarded_command(wiring: CommandWiring) -> Arc<dyn ToolHandler> {
    let CommandWiring {
        family,
        shell,
        shell_config,
        tool_config,
        working_directory,
        platform,
        policy,
        approval,
        managed,
        client_io,
        scratchpad,
    } = wiring;
    let inner = command_handler(
        shell,
        shell_config.clone(),
        tool_config.clone(),
        family.name().to_owned(),
        working_directory.clone(),
        managed,
        client_io,
    );
    let call_policy = Arc::new(ShellCallPolicy {
        flavor: shell_config.flavor,
        platform,
        root: working_directory,
        scratchpad,
        config: tool_config,
        tool: family.name().to_owned(),
        overrides: managed || family != ShellFamily::Bash,
        policy: policy.clone(),
    });
    let resolver = call_policy.clone();
    let guarded = Arc::new(PolicyGuardedTool::new(
        family.name(),
        policy,
        approval,
        Arc::new(move |invocation: &ToolInvocation| resolver.context(&invocation.arguments)),
        inner.clone(),
    ));
    Arc::new(ShellPolicyGuard {
        policy: call_policy,
        guarded,
        inner,
    })
}

pub(super) struct CallOverrides {
    pub(super) cwd: Option<String>,
    pub(super) requirements: Vec<PermissionRequirement>,
    pub(super) environment: Vec<(String, String)>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn analyze(
    flavor: ShellFlavor,
    platform: Platform,
    working_directory: &Path,
    listed_roots: &[PathBuf],
    scratchpad: Option<PathBuf>,
    command: &str,
    lists: &ShellCommandLists,
    overrides: Option<CallOverrides>,
) -> ShellAnalysis {
    let Ok(root) = parse_policy_path(platform, &working_directory.to_string_lossy()) else {
        return ShellAnalysis {
            mode: PermissionMode::Ask,
            rationale: vec!["the working directory is not a policy path".to_owned()],
            commands: Vec::new(),
            path_operands: Vec::new(),
            requirements: vec![PermissionRequirement::exact_command(command)],
        };
    };
    let listed = listed_roots
        .iter()
        .filter_map(|root| parse_policy_path(platform, &root.to_string_lossy()).ok());
    let mut context = ShellPolicyContext::new(platform, root)
        .with_scratchpad(scratchpad)
        .with_roots(listed);
    if let Some(overrides) = overrides {
        context = context
            .managed(flavor, overrides.cwd.as_deref(), overrides.requirements)
            .with_environment(overrides.environment);
    }
    analyze_shell(flavor, command, &context, lists)
}

pub(super) fn log_file_requirements(arguments: &Value) -> PermissionContext {
    if arguments["action"].as_str() == Some("read") {
        return PermissionContext::settled(PermissionMode::Always);
    }
    PermissionContext::deferred()
}

pub(super) fn stdin_requirements(
    shell: &SessionShell,
    flavor: ShellFlavor,
    arguments: &Value,
) -> PermissionContext {
    let session_id = arguments["session_id"].as_str().unwrap_or_default();
    let live = shell.managed.try_lock().ok().and_then(|sessions| {
        sessions
            .get(session_id)
            .map(|session| session.command.clone())
    });
    let command = live.or_else(|| {
        shell.orphan(session_id).and_then(|manifest| {
            SessionInfo::from_manifest(session_id, &manifest)
                .ok()
                .map(|info| info.command)
        })
    });
    pager_input_permission(flavor, session_id, command.as_deref())
}

pub(super) struct ShellCallArguments {
    pub(super) command: String,
    pub(super) cwd: Option<String>,
    pub(super) shell: Option<String>,
    env_names: Vec<String>,
    pub(super) environment: Vec<(String, String)>,
    timeout: Option<i64>,
    timeout_seconds: Option<f64>,
    hard_timeout: bool,
    pub(super) background: bool,
}

impl ShellCallArguments {
    pub(super) fn read(arguments: &Value) -> Result<Self, ToolError> {
        let command = arguments["command"].as_str().unwrap_or_default();
        if command.trim().is_empty() {
            return Err(ToolError::SchemaViolation {
                path: "/command".to_owned(),
                message: "must not be empty".to_owned(),
            });
        }
        let env = arguments.get("env").and_then(Value::as_object);
        Ok(Self {
            command: command.to_owned(),
            cwd: string_argument(arguments, "cwd").map(ToOwned::to_owned),
            shell: string_argument(arguments, "shell").map(ToOwned::to_owned),
            env_names: env
                .into_iter()
                .flat_map(|env| env.keys().cloned())
                .collect(),
            environment: env
                .into_iter()
                .flatten()
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_owned()))
                })
                .collect(),
            timeout: arguments["timeout"].as_i64(),
            timeout_seconds: arguments["timeout_seconds"].as_f64(),
            hard_timeout: arguments["hard_timeout"].as_bool().unwrap_or(false),
            background: arguments["background"].as_bool().unwrap_or(false),
        })
    }

    fn overrides(&self) -> CallOverrides {
        CallOverrides {
            cwd: self.cwd.clone(),
            requirements: override_requirements(self.shell.as_deref(), &self.env_names),
            environment: self.environment.clone(),
        }
    }

    pub(super) fn wait(&self, settings: &ShellCommandConfig) -> Duration {
        let requested = self
            .timeout
            .map(|seconds| seconds as f64)
            .or(self.timeout_seconds)
            .unwrap_or(settings.default_timeout as f64);
        let bounded = requested.min(settings.max_timeout_seconds).max(0.0);
        Duration::try_from_secs_f64(bounded).unwrap_or_default()
    }

    pub(super) fn legacy_wait(&self, settings: &ShellCommandConfig) -> u64 {
        self.timeout
            .filter(|seconds| *seconds != 0)
            .map_or(settings.default_timeout, |seconds| {
                u64::try_from(seconds).unwrap_or(0)
            })
    }

    pub(super) fn is_hard_timeout(&self) -> bool {
        self.hard_timeout || self.timeout.is_some()
    }
}

pub(super) fn string_argument<'a>(arguments: &'a Value, name: &str) -> Option<&'a str> {
    arguments.get(name).and_then(Value::as_str)
}

pub(super) fn render_seconds(timeout: Duration) -> String {
    let seconds = timeout.as_secs_f64();
    if seconds.fract() == 0.0 {
        format!("{seconds:.0}")
    } else {
        format!("{seconds}")
    }
}

pub(super) fn byte_limit(
    arguments: &Value,
    sink: &ToolOutputSink,
    max_inline_bytes: usize,
) -> usize {
    let requested = arguments["max_bytes"]
        .as_u64()
        .or_else(|| arguments["max_chars"].as_u64())
        .filter(|value| *value > 0)
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(max_inline_bytes);
    requested.min(sink.remaining_bytes().max(1))
}
