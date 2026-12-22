use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Map, Value};
use vibe_core::matching::NameFilter;
use vibe_core::policy::{
    ApprovalAgent, ApprovalDecision, ApprovalFuture, ApprovalRequest, PermissionStore, ToolGuard,
    TrustDecision, TrustRootKind,
};
use vibe_core::skills::SkillDiscovery;
use vibe_core::tools::builtins::{BuiltinTools, WebSearchAccess};
use vibe_core::tools::{
    ToolError, ToolHandler, ToolHandlerFuture, ToolInvocation, ToolOutputSink, ToolRegistry,
    ToolSpec, coerce_and_validate,
};
use vibe_core::workspace::{ReviewManager, Workspace, WorkspaceTools};

use vibe_core::platform::Platform;
use vibe_core::process::{
    ClientToolCapability, ClientToolIo, ClientToolPort, ClientToolRequest, ToolIoError,
    ToolIoFuture,
};
use vibe_core::tools::shell::{HostShells, ShellRollout, ShellTools};

use crate::client::interactive::InteractiveSessionToolFactory;
use crate::client::live::delegation::task_spec;
use crate::server::SessionToolFactory;

use vibe_core::parity::{REFERENCE_COMMIT, is_pin_commit, pinned_interpreter};

const CORPUS_RELATIVE: &str = ".parity/tool-surface-corpus.json";
const CORPUS_SCHEMA_VERSION: u32 = 5;
const CAPTURE_SCRIPT: &str = "scripts/parity/tool_surface.py";
const BASELINE_RELATIVE: &str = "crates/vibe-app-server/tests/tool-surface/baseline.json";
const DIGEST_RELATIVE: &str = "crates/vibe-app-server/tests/tool-surface/digest.json";
const DIGEST_SCHEMA_VERSION: u32 = 1;
const FIXTURES_RELATIVE: &str = "crates/vibe-app-server/tests/tool-surface/fixtures.json";
const FIXTURES_SCHEMA_VERSION: u32 = 2;
const MINIMUM_FIXTURES: usize = 86;
const GATES_RELATIVE: &str = "crates/vibe-app-server/tests/tool-surface/gates.json";
const GATES_SCHEMA_VERSION: u32 = 1;
const QUADRANTS_RELATIVE: &str = "crates/vibe-app-server/tests/tool-surface/quadrants.json";
const QUADRANTS_SCHEMA_VERSION: u32 = 1;
const DEFAULT_QUADRANT: &str = "rollout-off-gate-on";
const MINIMUM_MULTI_ARGUMENT_PROBES: usize = 9;
const DESCRIBED: &str = "<described>";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Corpus {
    schema_version: u32,
    reference: Reference,
    platform: String,
    tools: Vec<ReferenceTool>,
    #[serde(default)]
    managed_tools: Vec<ReferenceTool>,
    #[serde(default)]
    windows_tools: Vec<WindowsTool>,
    #[serde(default)]
    quadrants: Vec<Quadrant>,
    fixtures: Vec<Fixture>,
}

#[derive(Debug, Deserialize)]
struct Reference {
    commit: String,
}

#[derive(Debug, Deserialize)]
struct ReferenceTool {
    name: String,
    parameters: Value,
}

#[derive(Debug, Deserialize)]
struct WindowsTool {
    family: String,
    name: String,
    parameters: Value,
}

#[derive(Debug, Deserialize)]
struct Fixture {
    tool: String,
    case: String,
    arguments: Value,
    accepted: bool,
    #[serde(default)]
    rejection: Option<Rejection>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rejection {
    error: String,
    names_tool: bool,
    #[expect(dead_code, reason = "the pointers carry the same names, spelled fully")]
    arguments: Vec<String>,
    pointers: Vec<String>,
    #[expect(
        dead_code,
        reason = "the digest is a re-pin signal, not a local assertion"
    )]
    digest: Value,
}

#[derive(Debug, Deserialize)]
struct MultiArgumentProbe {
    tool: String,
    case: String,
    arguments: Value,
    rejection: Rejection,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gates {
    schema_version: u32,
    reference_commit: String,
    #[expect(dead_code, reason = "the platform documents the capture host")]
    platform: String,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    gates: Vec<Gate>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gate {
    case: String,
    enabled_tools: Vec<String>,
    disabled_tools: Vec<String>,
    names: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Quadrants {
    schema_version: u32,
    reference_commit: String,
    platform: String,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    quadrants: Vec<Quadrant>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Quadrant {
    case: String,
    managed_shell_rollout: bool,
    local_managed_shell_runtime_enabled: bool,
    names: Vec<String>,
    shell_names: Vec<String>,
    shell_classes: BTreeMap<String, String>,
}

impl Quadrants {
    fn case(&self, case: &str) -> &Quadrant {
        let found = self.quadrants.iter().find(|quadrant| quadrant.case == case);
        assert!(
            found.is_some(),
            "{QUADRANTS_RELATIVE} records no `{case}` quadrant"
        );
        found.expect("the quadrant was just asserted present")
    }
}

fn quadrants() -> Quadrants {
    let raw = fs::read_to_string(repo_root().join(QUADRANTS_RELATIVE))
        .expect("the quadrants are committed");
    let quadrants: Quadrants = serde_json::from_str(&raw).expect("the quadrant corpus parses");
    assert_eq!(
        quadrants.schema_version, QUADRANTS_SCHEMA_VERSION,
        "the quadrant layout moved; regenerate with `--quadrants`"
    );
    assert!(
        is_pin_commit(&quadrants.reference_commit),
        "the quadrants were captured from another commit than this build asserts"
    );
    quadrants
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Fixtures {
    schema_version: u32,
    reference_commit: String,
    #[expect(dead_code, reason = "the platform documents the capture host")]
    platform: String,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    fixtures: Vec<Fixture>,
    multi_argument: Vec<MultiArgumentProbe>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Digest {
    schema_version: u32,
    reference_commit: String,
    platform: String,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    tools: BTreeMap<String, Value>,
    managed_tools: BTreeMap<String, Value>,
    windows_tools: BTreeMap<String, BTreeMap<String, Value>>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Baseline {
    reference_commit: String,
    platform: String,
    note: String,
    quadrants: BTreeMap<String, QuadrantGap>,
    schema_divergence: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QuadrantGap {
    missing_names: BTreeSet<String>,
    extra_names: BTreeSet<String>,
}

impl Baseline {
    fn gap(&self, case: &str) -> &QuadrantGap {
        let found = self.quadrants.get(case);
        assert!(
            found.is_some(),
            "{BASELINE_RELATIVE} records no gap for `{case}`"
        );
        found.expect("the gap was just asserted present")
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

fn pinned_reference() -> Option<(PathBuf, PathBuf)> {
    let root = vibe_core::parity::replay::pinned_reference("tool-surface")?;
    let interpreter = pinned_interpreter(&root)?;
    Some((root, interpreter))
}

fn corpus() -> Option<Corpus> {
    let root = repo_root();
    let path = root.join(CORPUS_RELATIVE);
    if let Some((reference, interpreter)) = pinned_reference() {
        let capture = Command::new(interpreter)
            .arg(root.join(CAPTURE_SCRIPT))
            .arg("--reference")
            .arg(&reference)
            .arg("--output")
            .arg(&path)
            .current_dir(&root)
            .output()
            .expect("the capture script runs");
        assert!(
            capture.status.success(),
            "tool-surface capture failed: {}",
            String::from_utf8_lossy(&capture.stderr)
        );
    }
    let Ok(raw) = fs::read_to_string(&path) else {
        eprintln!(
            "skipping the tool-surface oracle: no corpus at {} and no pinned checkout on \
             {REFERENCE_COMMIT}",
            path.display()
        );
        return None;
    };
    let corpus: Corpus = serde_json::from_str(&raw).expect("the corpus parses");
    let stale = stale_reason_for(
        corpus.schema_version,
        &corpus.reference.commit,
        &vibe_core::parity::pin_commits(),
    );
    assert!(stale.is_none(), "{}", stale.unwrap_or_default());
    if let Some(reason) = skip_reason_for(&corpus.platform, running_platform()) {
        eprintln!("{reason}");
        return None;
    }
    Some(corpus)
}

fn running_platform() -> &'static str {
    std::env::consts::OS
}

fn skip_reason_for(captured_platform: &str, running: &str) -> Option<String> {
    (captured_platform != running).then(|| {
        format!(
            "skipping the tool-surface oracle: the corpus records the {captured_platform} \
             surface and this host is {running}"
        )
    })
}

fn stale_reason_for(
    captured_version: u32,
    captured_commit: &str,
    accepted: &[&str],
) -> Option<String> {
    if captured_version != CORPUS_SCHEMA_VERSION {
        return Some(format!(
            "the tool-surface corpus is at schema version {captured_version}, not the expected \
             {CORPUS_SCHEMA_VERSION}; regenerate it with {CAPTURE_SCRIPT}"
        ));
    }
    (!accepted.contains(&captured_commit)).then(|| {
        format!(
            "the tool-surface corpus was captured from {captured_commit}; accepted: {}; \
             regenerate it with {CAPTURE_SCRIPT}",
            accepted.join(", ")
        )
    })
}

struct RejectApproval;

impl ApprovalAgent for RejectApproval {
    fn request<'a>(&'a self, _request: ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async { Ok(ApprovalDecision::Deny) })
    }
}

async fn published_specs(web_search: bool) -> Vec<ToolSpec> {
    published_specs_with(web_search, ShellRollout::Legacy, posix_host()).await
}

fn posix_host() -> HostShells {
    HostShells {
        platform: Platform::Posix,
        git_bash: None,
        powershell: None,
    }
}

async fn published_specs_with(
    web_search: bool,
    rollout: ShellRollout,
    host: HostShells,
) -> Vec<ToolSpec> {
    let (_directory, registry) = published_registry_with(web_search, rollout, host).await;
    registry.list()
}

async fn published_registry_with(
    web_search: bool,
    rollout: ShellRollout,
    host: HostShells,
) -> (tempfile::TempDir, ToolRegistry) {
    published_registry_hosting(web_search, rollout, host, None).await
}

async fn published_registry_hosting(
    web_search: bool,
    rollout: ShellRollout,
    host: HostShells,
    client: Option<ClientToolIo>,
) -> (tempfile::TempDir, ToolRegistry) {
    let directory = tempfile::tempdir().expect("tempdir");
    let workspace = Arc::new(Workspace::open(directory.path()).expect("workspace"));
    let review = Arc::new(ReviewManager::new(workspace.clone()));
    let policy = PermissionStore::default();
    policy
        .set_trust(
            directory.path(),
            TrustDecision::Trusted,
            TrustRootKind::Workspace,
        )
        .await
        .expect("trust");
    let registry = ToolRegistry::default();
    let access = web_search.then(|| WebSearchAccess {
        endpoint: WebSearchAccess::DEFAULT_ENDPOINT.to_owned(),
        api_key: SecretString::from("probe"),
    });
    let guard = ToolGuard::new(policy, Arc::new(RejectApproval));
    guard
        .config
        .set_managed_shell_tools(rollout == ShellRollout::Managed);
    BuiltinTools::new(directory.path(), access)
        .register("session-1", SkillDiscovery::default(), &registry, &guard)
        .expect("universal tools register");
    WorkspaceTools::new(workspace, review)
        .register(&registry, &guard)
        .expect("workspace tools register");
    ShellTools::with_host(directory.path().join("home"), host)
        .register("session-1", directory.path(), &registry, client, &guard)
        .expect("the shell family registers");
    let (sender, _receiver) = tokio::sync::mpsc::channel(1);
    InteractiveSessionToolFactory {
        sender: crate::client::interactive::CallbackChannel::Shared(sender),
        plan_directory: Some(directory.path().to_path_buf()),
    }
    .register("session-1", &registry)
    .expect("interactive tools register");
    registry
        .register(task_spec(), Arc::new(UnreachableHandler))
        .expect("the subagent tool registers");
    (directory, registry)
}

struct TerminalHostingClient;

impl ClientToolPort for TerminalHostingClient {
    fn request<'a>(&'a self, _request: ClientToolRequest) -> ToolIoFuture<'a> {
        Box::pin(async {
            Err(ToolIoError::CapabilityNotAdvertised(
                ClientToolCapability::Terminal,
            ))
        })
    }

    fn supports(&self, capability: ClientToolCapability) -> bool {
        capability == ClientToolCapability::Terminal
    }
}

fn terminal_client() -> ClientToolIo {
    ClientToolIo::new("session-1", Arc::new(TerminalHostingClient))
}

#[tokio::test]
async fn the_published_surface_carries_the_registration_order_not_the_name_order() {
    let (directory, registry) =
        published_registry_with(false, ShellRollout::Legacy, posix_host()).await;
    let builtins = registry
        .list()
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();
    let mut alphabetical = builtins.clone();
    alphabetical.sort();
    assert_ne!(
        builtins, alphabetical,
        "the surface is published by name, which is the order this port used to carry"
    );
    assert_eq!(
        &builtins[..7],
        [
            "todo",
            "skill",
            "web_fetch",
            "read_file",
            "grep",
            "edit",
            "write_file"
        ]
    );
    assert_eq!(builtins.last().map(String::as_str), Some("task"));

    registry.set_guard(ToolGuard::new(
        PermissionStore::default(),
        Arc::new(RejectApproval),
    ));
    let catalog = crate::connector_catalog::resolve_catalog(
        &serde_json::json!({"connectors": [{
            "id": "drive-id",
            "name": "Drive",
            "status": {"is_ready": true},
            "tools": [{
                "name": "search",
                "description": "Search files",
                "inputSchema": {"type": "object"},
            }],
        }]}),
        "fingerprint",
    )
    .expect("the catalog resolves");
    let selection = crate::connector_catalog::ConnectorSelection {
        revision: catalog.revision.clone(),
        enable_connectors: true,
        settings: vec![crate::connector_catalog::ConnectorSetting {
            alias: "Drive".to_owned(),
            disabled: false,
            disabled_tools: BTreeSet::new(),
        }],
        enabled_tools: Vec::new(),
        disabled_tools: Vec::new(),
        implicit: false,
    };
    crate::connector_catalog::SessionConnectors {
        accepted: Some((catalog, selection)),
        account: Some(crate::connector_catalog::CatalogProvider {
            fingerprint: "fingerprint".to_owned(),
            base_url: "https://connectors.example".into(),
            api_key: "credential".into(),
        }),
        ..Default::default()
    }
    .publish_tools(&registry)
    .expect("the connector tool registers");
    let published = registry
        .list()
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();
    assert_eq!(&published[..builtins.len()], builtins.as_slice());
    assert_eq!(
        &published[builtins.len()..],
        ["connector_Drive_search"],
        "a connector integrated after the builtins publishes behind them"
    );
    drop(directory);
}

struct UnreachableHandler;

impl ToolHandler for UnreachableHandler {
    fn invoke<'a>(
        &'a self,
        _invocation: &'a ToolInvocation,
        _output: ToolOutputSink,
    ) -> ToolHandlerFuture<'a> {
        Box::pin(async {
            Err(ToolError::Unavailable(
                "the oracle never invokes a tool".to_owned(),
            ))
        })
    }
}

fn canonicalize(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    if key == "description" && value.is_string() {
                        (key.clone(), Value::String(DESCRIBED.to_owned()))
                    } else {
                        (key.clone(), canonicalize(value))
                    }
                })
                .collect::<Map<String, Value>>(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
        other => other.clone(),
    }
}

#[derive(Debug)]
struct Divergence {
    pointer: String,
    expected: String,
    actual: String,
}

fn diff(expected: &Value, actual: &Value, pointer: &str, found: &mut Vec<Divergence>) {
    match (expected, actual) {
        (Value::Object(expected_object), Value::Object(actual_object)) => {
            for key in expected_object
                .keys()
                .chain(actual_object.keys())
                .collect::<BTreeSet<_>>()
            {
                match (expected_object.get(key), actual_object.get(key)) {
                    (Some(left), Some(right)) => {
                        diff(left, right, &format!("{pointer}/{key}"), found);
                    }
                    (left, right) => found.push(Divergence {
                        pointer: format!("{pointer}/{key}"),
                        expected: render(left),
                        actual: render(right),
                    }),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                diff(left, right, &format!("{pointer}/{index}"), found);
            }
        }
        (left, right) if left != right => found.push(Divergence {
            pointer: pointer.to_owned(),
            expected: render(Some(left)),
            actual: render(Some(right)),
        }),
        _ => {}
    }
}

fn render(value: Option<&Value>) -> String {
    value.map_or_else(|| "<absent>".to_owned(), ToString::to_string)
}

fn baseline() -> Baseline {
    let raw = fs::read_to_string(repo_root().join(BASELINE_RELATIVE)).expect("baseline");
    serde_json::from_str(&raw).expect("the baseline parses")
}

#[tokio::test]
async fn the_published_tool_surface_matches_the_reference_except_for_the_recorded_gap() {
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/tool-surface/baseline.json",
    );
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/tool-surface/digest.json",
    );
    let Some(corpus) = corpus() else {
        return;
    };
    let reference_names = corpus
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<BTreeSet<_>>();
    let published = published_specs(reference_names.contains("web_search")).await;

    let published_names = published
        .iter()
        .map(|spec| spec.name.clone())
        .collect::<BTreeSet<_>>();
    let missing = reference_names
        .difference(&published_names)
        .cloned()
        .collect::<BTreeSet<_>>();
    let extra = published_names
        .difference(&reference_names)
        .cloned()
        .collect::<BTreeSet<_>>();

    let mut schema_divergence: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut report = Vec::new();
    let mut conformant_schemas = 0;
    for tool in &corpus.tools {
        let Some(spec) = published.iter().find(|spec| spec.name == tool.name) else {
            continue;
        };
        let mut found = Vec::new();
        diff(
            &canonicalize(&tool.parameters),
            &canonicalize(&spec.input_schema),
            "",
            &mut found,
        );
        if found.is_empty() {
            conformant_schemas += 1;
            continue;
        }
        for divergence in &found {
            report.push(format!(
                "tool `{}` diverges at {}: expected {}, got {}",
                tool.name, divergence.pointer, divergence.expected, divergence.actual
            ));
        }
        schema_divergence.insert(
            tool.name.clone(),
            found
                .into_iter()
                .map(|divergence| divergence.pointer)
                .collect(),
        );
    }

    let matched_names = reference_names.len() - missing.len();
    println!(
        "tool surface: {matched_names}/{} names, {conformant_schemas}/{} schemas",
        reference_names.len(),
        reference_names.len()
    );
    for line in &report {
        println!("{line}");
    }
    if !extra.is_empty() {
        println!(
            "invented names: {}",
            extra.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }

    let baseline = baseline();
    assert!(
        is_pin_commit(&baseline.reference_commit),
        "the baseline records another reference commit"
    );
    let gap = baseline.gap(DEFAULT_QUADRANT);
    if gap.missing_names.is_empty() && gap.extra_names.is_empty() {
        assert_eq!(
            published_names.len(),
            reference_names.len(),
            "the published name count left the reference count"
        );
    }
    assert_eq!(baseline.platform, corpus.platform, "baseline platform");
    assert_eq!(
        (&missing, &extra),
        (&gap.missing_names, &gap.extra_names),
        "the tool surface moved away from the gap recorded for {DEFAULT_QUADRANT}; regenerate \
         {BASELINE_RELATIVE} only when the change is the intended one"
    );
    assert_eq!(
        schema_divergence, baseline.schema_divergence,
        "the published schemas moved away from the recorded gap; regenerate \
         {BASELINE_RELATIVE} only when the change is the intended one"
    );
}

#[tokio::test]
async fn the_managed_shell_surface_matches_the_reference_under_its_rollout() {
    let Some(corpus) = corpus() else {
        return;
    };
    let reference_names = corpus
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<BTreeSet<_>>();
    let published = published_specs_with(
        reference_names.contains("web_search"),
        ShellRollout::Managed,
        posix_host(),
    )
    .await
    .into_iter()
    .map(|spec| (spec.name.clone(), spec))
    .collect::<BTreeMap<_, _>>();

    let mut report = Vec::new();
    let mut missing = BTreeSet::new();
    let mut conformant = 0;
    let mut schema_divergence: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for tool in &corpus.managed_tools {
        let Some(spec) = published.get(&tool.name) else {
            missing.insert(tool.name.clone());
            continue;
        };
        let mut found = Vec::new();
        diff(
            &canonicalize(&tool.parameters),
            &canonicalize(&spec.input_schema),
            "",
            &mut found,
        );
        if found.is_empty() {
            conformant += 1;
            continue;
        }
        for divergence in &found {
            report.push(format!(
                "tool `{}` diverges at {}: expected {}, got {}",
                tool.name, divergence.pointer, divergence.expected, divergence.actual
            ));
        }
        schema_divergence.insert(
            tool.name.clone(),
            found
                .into_iter()
                .map(|divergence| divergence.pointer)
                .collect(),
        );
    }
    println!(
        "managed shell surface: {}/{} names, {conformant}/{} schemas",
        corpus.managed_tools.len() - missing.len(),
        corpus.managed_tools.len(),
        corpus.managed_tools.len()
    );
    for line in &report {
        println!("{line}");
    }
    for name in [
        "bash",
        "bash_output",
        "bash_stdin",
        "bash_sessions",
        "bash_log_file",
    ] {
        assert!(
            published.contains_key(name),
            "the managed rollout must publish `{name}`"
        );
    }
    assert!(
        missing.is_empty(),
        "the managed rollout does not publish: {}",
        missing.into_iter().collect::<Vec<_>>().join(", ")
    );
    let managed_names = corpus
        .managed_tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        schema_divergence,
        recorded_schema_divergence(&managed_names),
        "the managed shell schemas moved away from the gap {BASELINE_RELATIVE} records:\n{}",
        report.join("\n")
    );
}

fn recorded_schema_divergence(names: &BTreeSet<String>) -> BTreeMap<String, BTreeSet<String>> {
    baseline()
        .schema_divergence
        .into_iter()
        .filter(|(tool, _)| names.contains(tool))
        .collect()
}

#[tokio::test]
async fn the_windows_families_match_the_reference_on_a_windows_host() {
    let Some(corpus) = corpus() else {
        return;
    };
    assert!(
        !corpus.windows_tools.is_empty(),
        "the corpus carries no Windows family"
    );
    let hosts = [
        (
            "git_bash",
            HostShells {
                platform: Platform::Windows,
                git_bash: Some(PathBuf::from(r"C:\Program Files\Git\bin\bash.exe")),
                powershell: Some(PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")),
            },
        ),
        (
            "powershell",
            HostShells {
                platform: Platform::Windows,
                git_bash: None,
                powershell: Some(PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")),
            },
        ),
    ];

    let mut report = Vec::new();
    let mut missing = BTreeSet::new();
    let mut conformant = 0;
    let mut expected = 0;
    for (family, host) in hosts {
        let published = published_specs_with(false, ShellRollout::Managed, host)
            .await
            .into_iter()
            .map(|spec| (spec.name.clone(), spec))
            .collect::<BTreeMap<_, _>>();
        for tool in corpus
            .windows_tools
            .iter()
            .filter(|tool| tool.family == family)
        {
            expected += 1;
            let Some(spec) = published.get(&tool.name) else {
                missing.insert(tool.name.clone());
                continue;
            };
            let mut found = Vec::new();
            diff(
                &canonicalize(&tool.parameters),
                &canonicalize(&spec.input_schema),
                "",
                &mut found,
            );
            if found.is_empty() {
                conformant += 1;
            }
            for divergence in &found {
                report.push(format!(
                    "tool `{}` diverges at {}: expected {}, got {}",
                    tool.name, divergence.pointer, divergence.expected, divergence.actual
                ));
            }
        }
        let other = if family == "git_bash" {
            "powershell"
        } else {
            "git_bash"
        };
        for name in corpus
            .windows_tools
            .iter()
            .filter(|tool| tool.family == other)
            .map(|tool| &tool.name)
        {
            assert!(
                !published.contains_key(name),
                "a {family} host published `{name}`"
            );
        }
    }
    println!(
        "windows shell surface: {}/{expected} names, {conformant}/{expected} schemas",
        expected - missing.len()
    );
    for line in &report {
        println!("{line}");
    }
    assert!(
        missing.is_empty(),
        "a Windows host does not publish: {}",
        missing.into_iter().collect::<Vec<_>>().join(", ")
    );
    assert!(report.is_empty(), "{}", report.join("\n"));
}

#[tokio::test]
async fn no_windows_family_name_reaches_a_posix_surface() {
    let Some(corpus) = corpus() else {
        return;
    };
    for rollout in [ShellRollout::Legacy, ShellRollout::Managed] {
        let published = published_specs_with(false, rollout, posix_host())
            .await
            .into_iter()
            .map(|spec| spec.name)
            .collect::<BTreeSet<_>>();
        for tool in &corpus.windows_tools {
            assert!(
                !published.contains(&tool.name),
                "a POSIX host published `{}`",
                tool.name
            );
        }
    }
}

#[test]
fn arguments_the_reference_rejects_are_rejected_here_too() {
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/tool-surface/fixtures.json",
    );
    let root = repo_root();
    let raw = fs::read_to_string(root.join(FIXTURES_RELATIVE)).expect("the fixtures are committed");
    let fixtures: Fixtures = serde_json::from_str(&raw).expect("the fixtures parse");
    assert_eq!(
        fixtures.schema_version, FIXTURES_SCHEMA_VERSION,
        "the fixture layout moved; regenerate with `--fixtures`"
    );
    assert!(
        is_pin_commit(&fixtures.reference_commit),
        "the fixtures were captured from another commit than this build asserts"
    );

    let digest = digest();
    assert_eq!(
        digest.reference_commit, fixtures.reference_commit,
        "a fixture and the schema it is validated against must describe the same surface"
    );

    let mut checked = 0;
    let mut wrongly_accepted = Vec::new();
    let mut stricter_than_the_reference = Vec::new();
    let mut anonymous = Vec::new();
    let mut divergent_pointers = Vec::new();
    for fixture in &fixtures.fixtures {
        let Some(schema) = digest.tools.get(&fixture.tool) else {
            continue;
        };
        checked += 1;
        let mut arguments = fixture.arguments.clone();
        let verdict: Result<(), ToolError> =
            coerce_and_validate(&fixture.tool, &mut arguments, schema);
        match (fixture.accepted, verdict) {
            (false, Ok(())) => wrongly_accepted.push(format!(
                "{}/{}: {}",
                fixture.tool, fixture.case, fixture.arguments
            )),
            (true, Err(error)) => stricter_than_the_reference
                .push(format!("{}/{}: {error}", fixture.tool, fixture.case)),
            (false, Err(error)) => {
                let Some(rejection) = &fixture.rejection else {
                    continue;
                };
                audit_rejection(
                    &fixture.tool,
                    &fixture.case,
                    &error,
                    rejection,
                    &mut anonymous,
                    &mut divergent_pointers,
                );
            }
            (true, Ok(())) => {}
        }
    }

    println!(
        "argument fixtures: {checked}/{} replayed with the reference verdict, {} wrongly accepted, \
         {} stricter than the reference, {} anonymous, {} with divergent pointers",
        fixtures.fixtures.len(),
        wrongly_accepted.len(),
        stricter_than_the_reference.len(),
        anonymous.len(),
        divergent_pointers.len()
    );
    assert!(
        wrongly_accepted.is_empty(),
        "arguments the reference rejects were accepted here: {}",
        wrongly_accepted.join("; ")
    );
    assert!(
        stricter_than_the_reference.is_empty(),
        "arguments the reference accepts were rejected here: {}",
        stricter_than_the_reference.join("; ")
    );
    assert!(
        anonymous.is_empty(),
        "a rejection must name the tool that refused the call: {}",
        anonymous.join("; ")
    );
    assert!(
        divergent_pointers.is_empty(),
        "a rejection must name the same arguments the reference named: {}",
        divergent_pointers.join("; ")
    );
    assert_eq!(
        checked,
        fixtures.fixtures.len(),
        "every committed fixture names a tool the digest publishes"
    );
    assert!(
        checked >= MINIMUM_FIXTURES,
        "the fixture set shrank to {checked}"
    );
    vibe_core::parity::figures::assert_figures(
        "tool argument parity:",
        "crates/vibe-app-server/tests/tool-surface/fixtures.json",
        vibe_core::parity::figures::Figures::decided(checked, checked, 0),
        serde_json::json!({}),
    );
}

fn audit_rejection(
    tool: &str,
    case: &str,
    error: &ToolError,
    rejection: &Rejection,
    anonymous: &mut Vec<String>,
    divergent_pointers: &mut Vec<String>,
) {
    let ToolError::InvalidArguments { violations, .. } = error else {
        anonymous.push(format!(
            "{tool}/{case}: {error} is not an argument rejection"
        ));
        return;
    };
    let message = error.to_string();
    if rejection.names_tool && !message.contains(tool) {
        anonymous.push(format!("{tool}/{case}: {message}"));
    }
    let reported = violations
        .iter()
        .map(|violation| violation.path.clone())
        .collect::<BTreeSet<_>>();
    let expected = rejection.pointers.iter().cloned().collect::<BTreeSet<_>>();
    if reported != expected {
        divergent_pointers.push(format!(
            "{tool}/{case}: the reference {} named {expected:?}, this port named {reported:?}",
            rejection.error
        ));
    }
}

#[test]
fn a_rejection_names_every_argument_the_reference_names() {
    let root = repo_root();
    let raw = fs::read_to_string(root.join(FIXTURES_RELATIVE)).expect("the fixtures are committed");
    let fixtures: Fixtures = serde_json::from_str(&raw).expect("the fixtures parse");
    let digest = digest();

    let mut checked = 0;
    let mut anonymous = Vec::new();
    let mut divergent_pointers = Vec::new();
    let mut accepted = Vec::new();
    for probe in &fixtures.multi_argument {
        let Some(schema) = digest.tools.get(&probe.tool) else {
            continue;
        };
        assert!(
            probe.rejection.pointers.len() > 1,
            "{}/{} is not a multi-argument probe",
            probe.tool,
            probe.case
        );
        checked += 1;
        let mut arguments = probe.arguments.clone();
        match coerce_and_validate(&probe.tool, &mut arguments, schema) {
            Ok(()) => accepted.push(format!("{}/{}", probe.tool, probe.case)),
            Err(error) => audit_rejection(
                &probe.tool,
                &probe.case,
                &error,
                &probe.rejection,
                &mut anonymous,
                &mut divergent_pointers,
            ),
        }
    }

    println!(
        "multi-argument probes: {checked}/{} replayed, {} accepted, {} anonymous, {} with \
         divergent pointers",
        fixtures.multi_argument.len(),
        accepted.len(),
        anonymous.len(),
        divergent_pointers.len()
    );
    assert!(
        accepted.is_empty(),
        "payloads the reference rejects were accepted here: {}",
        accepted.join("; ")
    );
    assert!(
        anonymous.is_empty(),
        "a rejection must name the tool that refused the call: {}",
        anonymous.join("; ")
    );
    assert!(
        divergent_pointers.is_empty(),
        "a rejection must name every argument the reference named: {}",
        divergent_pointers.join("; ")
    );
    assert!(
        checked >= MINIMUM_MULTI_ARGUMENT_PROBES,
        "the multi-argument probe set shrank to {checked}"
    );
}

#[tokio::test]
async fn the_configured_filters_publish_what_the_reference_publishes() {
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/tool-surface/gates.json",
    );
    let root = repo_root();
    let raw = fs::read_to_string(root.join(GATES_RELATIVE)).expect("the gate corpus is committed");
    let gates: Gates = serde_json::from_str(&raw).expect("the gate corpus parses");
    assert_eq!(
        gates.schema_version, GATES_SCHEMA_VERSION,
        "the gate layout moved; regenerate with `--gates`"
    );
    assert!(
        is_pin_commit(&gates.reference_commit),
        "the gates were captured from another commit than this build asserts"
    );

    let unfiltered = gates
        .gates
        .iter()
        .find(|gate| gate.enabled_tools.is_empty() && gate.disabled_tools.is_empty())
        .expect("the corpus records the unfiltered surface");
    let (_directory, registry) =
        published_registry_with(false, ShellRollout::Legacy, posix_host()).await;
    let here = registry
        .available(None, &NameFilter::default())
        .into_iter()
        .map(|spec| spec.name)
        .collect::<BTreeSet<_>>();
    let shared = unfiltered
        .names
        .iter()
        .filter(|name| here.contains(*name))
        .cloned()
        .collect::<BTreeSet<_>>();

    let mut divergent = Vec::new();
    for gate in &gates.gates {
        let enabled =
            (!gate.enabled_tools.is_empty()).then(|| NameFilter::new(&gate.enabled_tools));
        let disabled = NameFilter::new(&gate.disabled_tools);
        let published = registry
            .available(enabled.as_ref(), &disabled)
            .into_iter()
            .map(|spec| spec.name)
            .filter(|name| shared.contains(name))
            .collect::<BTreeSet<_>>();
        let expected = gate
            .names
            .iter()
            .filter(|name| shared.contains(*name))
            .cloned()
            .collect::<BTreeSet<_>>();
        if published != expected {
            divergent.push(format!(
                "{}: reference published {expected:?}, this port published {published:?}",
                gate.case
            ));
        }
    }

    println!(
        "filter gates: {}/{} replayed over {} shared names",
        gates.gates.len() - divergent.len(),
        gates.gates.len(),
        shared.len()
    );
    assert!(
        !shared.is_empty(),
        "the two surfaces share no name, so the gate comparison would be vacuous"
    );
    assert!(
        divergent.is_empty(),
        "the configured filters diverge from the reference: {}",
        divergent.join("; ")
    );
    vibe_core::parity::figures::assert_figures(
        "tool filter gates parity:",
        "crates/vibe-app-server/tests/tool-surface/gates.json",
        vibe_core::parity::figures::Figures::decided(gates.gates.len(), gates.gates.len(), 0),
        serde_json::json!({ "shared": shared.len() }),
    );
}

fn reference_class_priority(class: &str) -> Option<i32> {
    match class {
        "ExperimentalBash" | "ExperimentalGitBash" | "ExperimentalWindowsShell" => Some(10),
        "Bash" | "GitBash" | "WindowsShell" | "BashOutput" | "BashStdin" | "BashSessions"
        | "BashLogFile" => Some(0),
        _ => None,
    }
}

#[tokio::test]
async fn the_four_surface_quadrants_publish_what_the_reference_publishes() {
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/tool-surface/quadrants.json",
    );
    let quadrants = quadrants();
    let baseline = baseline();
    assert_eq!(
        baseline.quadrants.keys().cloned().collect::<BTreeSet<_>>(),
        quadrants
            .quadrants
            .iter()
            .map(|quadrant| quadrant.case.clone())
            .collect::<BTreeSet<_>>(),
        "the baseline and the quadrant corpus disagree on which combinations exist"
    );

    let mut divergent = Vec::new();
    let mut matched = 0_usize;
    for quadrant in &quadrants.quadrants {
        let expected = quadrant.names.iter().cloned().collect::<BTreeSet<_>>();
        let rollout = if quadrant.managed_shell_rollout {
            ShellRollout::Managed
        } else {
            ShellRollout::Legacy
        };
        let client = (!quadrant.local_managed_shell_runtime_enabled).then(terminal_client);
        let (_directory, registry) = published_registry_hosting(
            expected.contains("web_search"),
            rollout,
            posix_host(),
            client,
        )
        .await;
        let specs = registry.list();
        for (name, class) in &quadrant.shell_classes {
            let served = specs.iter().find(|spec| &spec.name == name);
            let Some(served) = served else {
                divergent.push(format!(
                    "{}: {name} is served by {class} upstream and is not published here",
                    quadrant.case
                ));
                continue;
            };
            let Some(expected) = reference_class_priority(class) else {
                divergent.push(format!(
                    "{}: {QUADRANTS_RELATIVE} names {class}, which no variant here is bound to",
                    quadrant.case
                ));
                continue;
            };
            if served.selection_priority != expected {
                divergent.push(format!(
                    "{}: {name} must be served by {class} at priority {expected}, measured {}",
                    quadrant.case, served.selection_priority
                ));
            }
        }
        let published = specs
            .into_iter()
            .map(|spec| spec.name)
            .collect::<BTreeSet<_>>();
        let gap = QuadrantGap {
            missing_names: expected.difference(&published).cloned().collect(),
            extra_names: published.difference(&expected).cloned().collect(),
        };
        if &gap == baseline.gap(&quadrant.case) {
            matched = matched.saturating_add(1);
        } else {
            divergent.push(format!(
                "{}: recorded {:?}, measured {gap:?}",
                quadrant.case,
                baseline.gap(&quadrant.case)
            ));
        }
    }

    println!(
        "surface quadrants: {matched}/{} replayed against the gap recorded for each at {}",
        quadrants.quadrants.len(),
        &quadrants.reference_commit[..12]
    );
    assert!(
        divergent.is_empty(),
        "a quadrant moved away from its recorded gap or from the variant serving a shell name; \
         regenerate {BASELINE_RELATIVE} only when the change is the intended one: {}",
        divergent.join("; ")
    );

    let withheld = quadrants.case("rollout-on-gate-off");
    let legacy = quadrants.case(DEFAULT_QUADRANT);
    assert_eq!(withheld.shell_names, legacy.shell_names);
    assert_eq!(withheld.shell_classes, legacy.shell_classes);
    assert_eq!(
        withheld.shell_names.len(),
        1,
        "the withheld quadrant publishes more than one shell name"
    );
    let open = quadrants
        .quadrants
        .iter()
        .map(|quadrant| baseline.gap(&quadrant.case))
        .filter(|gap| !gap.missing_names.is_empty() || !gap.extra_names.is_empty())
        .collect::<Vec<_>>();
    let total = quadrants.quadrants.len();
    vibe_core::parity::figures::assert_figures(
        "tool surface quadrants parity:",
        "crates/vibe-app-server/tests/tool-surface/quadrants.json",
        vibe_core::parity::figures::Figures {
            conformant: total - open.len(),
            accepted: 0,
            total,
            accepted_differences: 0,
            gap_differences: open
                .iter()
                .map(|gap| gap.missing_names.len() + gap.extra_names.len())
                .sum(),
            prose_differences: 0,
        },
        serde_json::json!({ "matched": matched }),
    );
}

#[tokio::test]
async fn the_committed_quadrants_match_a_freshly_captured_corpus() {
    let Some(corpus) = corpus() else {
        return;
    };
    let quadrants = quadrants();
    assert_eq!(quadrants.platform, corpus.platform, "quadrant platform");
    assert_eq!(
        quadrants.quadrants, corpus.quadrants,
        "the committed quadrants disagree with the pinned reference; regenerate them with \
         `{CAPTURE_SCRIPT} --quadrants`"
    );
}

#[tokio::test]
async fn the_committed_fixtures_match_a_freshly_captured_corpus() {
    let Some(corpus) = corpus() else {
        return;
    };
    let root = repo_root();
    let raw = fs::read_to_string(root.join(FIXTURES_RELATIVE)).expect("the fixtures are committed");
    let fixtures: Fixtures = serde_json::from_str(&raw).expect("the fixtures parse");

    let committed = fixtures
        .fixtures
        .iter()
        .map(|fixture| ((&fixture.tool, &fixture.case), fixture.accepted))
        .collect::<BTreeMap<_, _>>();
    let captured = corpus
        .fixtures
        .iter()
        .map(|fixture| ((&fixture.tool, &fixture.case), fixture.accepted))
        .collect::<BTreeMap<_, _>>();

    let divergent = captured
        .iter()
        .filter(|((tool, case), accepted)| {
            committed
                .get(&(*tool, *case))
                .is_none_or(|held| held != *accepted)
        })
        .map(|((tool, case), accepted)| format!("{tool}/{case}: reference says {accepted}"))
        .collect::<Vec<_>>();

    assert!(
        divergent.is_empty(),
        "the committed fixtures disagree with the pinned reference; regenerate them with \
         `scripts/parity/tool_surface.py --fixtures`: {}",
        divergent.join("; ")
    );
    assert_eq!(committed.len(), captured.len());
}

#[test]
fn a_corpus_from_another_commit_or_layout_fails_and_one_from_another_platform_skips() {
    let accepted = [REFERENCE_COMMIT];
    let moved = stale_reason_for(
        CORPUS_SCHEMA_VERSION,
        "0123456789abcdef0123456789abcdef01234567",
        &accepted,
    )
    .expect("a corpus from another commit cannot answer");
    assert!(moved.contains(REFERENCE_COMMIT), "{moved}");
    assert!(moved.contains("0123456789abcdef"), "{moved}");

    let stale = stale_reason_for(1, REFERENCE_COMMIT, &accepted)
        .expect("an older corpus layout cannot answer");
    assert!(stale.contains(CAPTURE_SCRIPT), "{stale}");
    assert!(stale_reason_for(CORPUS_SCHEMA_VERSION, REFERENCE_COMMIT, &accepted).is_none());

    let elsewhere =
        skip_reason_for("windows", "linux").expect("a corpus from another platform cannot answer");
    assert!(
        elsewhere.contains("windows") && elsewhere.contains("linux"),
        "{elsewhere}"
    );
    assert!(skip_reason_for(running_platform(), running_platform()).is_none());
}

fn digest() -> Digest {
    let raw = fs::read_to_string(repo_root().join(DIGEST_RELATIVE)).expect("digest");
    let digest: Digest = serde_json::from_str(&raw).expect("the digest parses");
    assert_eq!(
        digest.schema_version, DIGEST_SCHEMA_VERSION,
        "the digest is at another layout; regenerate it with {CAPTURE_SCRIPT} --digest"
    );
    assert!(
        is_pin_commit(&digest.reference_commit),
        "the digest records another reference commit"
    );
    digest
}

fn diff_surface(
    label: &str,
    expected: &BTreeMap<String, Value>,
    published: &BTreeMap<String, ToolSpec>,
) -> (usize, Vec<String>, BTreeMap<String, Vec<Divergence>>) {
    let mut report = Vec::new();
    let mut divergent = BTreeMap::new();
    let mut conformant = 0_usize;
    for (name, parameters) in expected {
        let Some(spec) = published.get(name) else {
            report.push(format!(
                "{label}: `{name}` is in the digest and is not published"
            ));
            continue;
        };
        let mut found = Vec::new();
        diff(
            &canonicalize(parameters),
            &canonicalize(&spec.input_schema),
            "",
            &mut found,
        );
        if found.is_empty() {
            conformant = conformant.saturating_add(1);
            continue;
        }
        divergent.insert(name.clone(), found);
    }
    (conformant, report, divergent)
}

fn hold_to_the_ledger(
    label: &str,
    expected: &BTreeMap<String, Value>,
    divergent: BTreeMap<String, Vec<Divergence>>,
    report: &mut Vec<String>,
) -> usize {
    let names = expected.keys().cloned().collect::<BTreeSet<_>>();
    let recorded = recorded_schema_divergence(&names);
    let mut ledgered = 0_usize;
    for name in &names {
        let found = divergent.get(name).map(Vec::as_slice).unwrap_or_default();
        let pointers = found
            .iter()
            .map(|divergence| divergence.pointer.clone())
            .collect::<BTreeSet<_>>();
        let allowed = recorded.get(name).cloned().unwrap_or_default();
        for divergence in found {
            if !allowed.contains(&divergence.pointer) {
                report.push(format!(
                    "{label}: tool `{name}` diverges at {}: expected {}, got {}",
                    divergence.pointer, divergence.expected, divergence.actual
                ));
            }
        }
        for pointer in allowed.difference(&pointers) {
            report.push(format!(
                "{label}: tool `{name}` no longer diverges at {pointer}; remove it from \
                 {BASELINE_RELATIVE}"
            ));
        }
        if !found.is_empty() && pointers == allowed {
            ledgered = ledgered.saturating_add(1);
        }
    }
    ledgered
}

async fn published_by_name(
    web_search: bool,
    rollout: ShellRollout,
    host: HostShells,
) -> BTreeMap<String, ToolSpec> {
    published_specs_with(web_search, rollout, host)
        .await
        .into_iter()
        .map(|spec| (spec.name.clone(), spec))
        .collect()
}

#[tokio::test]
async fn the_published_surface_matches_the_committed_digest() {
    let digest = digest();
    let invented = recorded_invented_names();
    let web_search = digest.tools.contains_key("web_search");
    let mut report = Vec::new();
    let mut conformant = 0;
    let mut ledgered = 0;
    let mut expected = digest.tools.len() + digest.managed_tools.len();

    for (label, canonical, published) in [
        (
            "tool surface",
            &digest.tools,
            published_by_name(web_search, ShellRollout::Legacy, posix_host()).await,
        ),
        (
            "managed shell surface",
            &digest.managed_tools,
            published_by_name(web_search, ShellRollout::Managed, posix_host()).await,
        ),
    ] {
        let (matched, mut lines, divergent) = diff_surface(label, canonical, &published);
        conformant += matched;
        ledgered += hold_to_the_ledger(label, canonical, divergent, &mut lines);
        for name in published.keys() {
            if !canonical.contains_key(name) && !invented.contains(name) {
                lines.push(format!(
                    "{label}: `{name}` is published and is not in the digest"
                ));
            }
        }
        report.append(&mut lines);
    }

    for (family, host) in windows_hosts() {
        let Some(canonical) = digest.windows_tools.get(family) else {
            report.push(format!("the digest carries no `{family}` family"));
            continue;
        };
        expected += canonical.len();
        let published = published_by_name(false, ShellRollout::Managed, host).await;
        let (matched, mut lines, divergent) = diff_surface(family, canonical, &published);
        conformant += matched;
        ledgered += hold_to_the_ledger(family, canonical, divergent, &mut lines);
        for name in published.keys() {
            if !canonical.contains_key(name)
                && !digest.tools.contains_key(name)
                && !digest.managed_tools.contains_key(name)
                && !invented.contains(name)
            {
                lines.push(format!(
                    "{family}: `{name}` is published and is in no digest surface"
                ));
            }
        }
        report.append(&mut lines);
    }

    println!(
        "tool-surface conformance: {conformant}/{expected} schemas match the committed digest at \
         {}, {ledgered} differ only at the pointers {BASELINE_RELATIVE} records",
        &digest.reference_commit[..12]
    );
    assert!(report.is_empty(), "{}", report.join("\n"));
    assert_eq!(
        conformant + ledgered,
        expected,
        "every digest entry must be published and conformant or recorded"
    );
    vibe_core::parity::figures::assert_figures(
        "tool surface parity:",
        "crates/vibe-app-server/tests/tool-surface/digest.json",
        vibe_core::parity::figures::Figures {
            conformant,
            accepted: 0,
            total: expected,
            accepted_differences: 0,
            gap_differences: ledgered,
            prose_differences: 0,
        },
        serde_json::json!({}),
    );
}

fn recorded_invented_names() -> BTreeSet<String> {
    let baseline = baseline();
    let mut gaps = baseline.quadrants.values();
    let first = gaps
        .next()
        .map(|gap| gap.extra_names.clone())
        .unwrap_or_default();
    gaps.fold(first, |common, gap| {
        common.intersection(&gap.extra_names).cloned().collect()
    })
}

fn windows_hosts() -> [(&'static str, HostShells); 2] {
    [
        (
            "git_bash",
            HostShells {
                platform: Platform::Windows,
                git_bash: Some(PathBuf::from(r"C:\Program Files\Git\bin\bash.exe")),
                powershell: Some(PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")),
            },
        ),
        (
            "powershell",
            HostShells {
                platform: Platform::Windows,
                git_bash: None,
                powershell: Some(PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")),
            },
        ),
    ]
}

#[test]
fn the_committed_digest_still_says_what_the_reference_says() {
    let Some(corpus) = corpus() else {
        return;
    };
    let digest = digest();
    assert_eq!(digest.platform, corpus.platform, "digest platform");
    let derived = corpus
        .tools
        .iter()
        .map(|tool| (tool.name.clone(), canonicalize(&tool.parameters)))
        .collect::<BTreeMap<_, _>>();
    let recorded = digest
        .tools
        .iter()
        .map(|(name, parameters)| (name.clone(), canonicalize(parameters)))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        derived, recorded,
        "the digest drifted from the reference; regenerate it with {CAPTURE_SCRIPT} --digest"
    );
    let derived_managed = corpus
        .managed_tools
        .iter()
        .map(|tool| (tool.name.clone(), canonicalize(&tool.parameters)))
        .collect::<BTreeMap<_, _>>();
    let recorded_managed = digest
        .managed_tools
        .iter()
        .map(|(name, parameters)| (name.clone(), canonicalize(parameters)))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(derived_managed, recorded_managed, "managed surface digest");
    for tool in &corpus.windows_tools {
        assert_eq!(
            digest
                .windows_tools
                .get(&tool.family)
                .and_then(|family| family.get(&tool.name))
                .map(canonicalize),
            Some(canonicalize(&tool.parameters)),
            "`{}` diverges from the reference in the digest",
            tool.name
        );
    }
}

#[test]
fn the_digest_carries_no_reference_prose() {
    let digest = digest();
    let surfaces = digest
        .tools
        .values()
        .chain(digest.managed_tools.values())
        .chain(digest.windows_tools.values().flat_map(BTreeMap::values));
    for schema in surfaces {
        let mut offenders = Vec::new();
        collect_descriptions(schema, "", &mut offenders);
        assert!(
            offenders.is_empty(),
            "the digest carries reference prose at {}",
            offenders.join(", ")
        );
    }
}

fn collect_descriptions(schema: &Value, pointer: &str, offenders: &mut Vec<String>) {
    match schema {
        Value::Object(object) => {
            for (key, value) in object {
                let child = format!("{pointer}/{key}");
                if key == "description" && value.as_str().is_some_and(|text| text != DESCRIBED) {
                    offenders.push(child);
                } else {
                    collect_descriptions(value, &child, offenders);
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_descriptions(item, &format!("{pointer}/{index}"), offenders);
            }
        }
        _ => {}
    }
}

#[test]
fn the_corpus_stays_out_of_the_repository_and_the_baseline_carries_no_prose() {
    let ignored = Command::new("git")
        .args(["check-ignore", CORPUS_RELATIVE])
        .current_dir(repo_root())
        .output()
        .expect("git check-ignore runs");
    assert!(
        ignored.status.success(),
        "{CORPUS_RELATIVE} must stay out of the repository: it holds reference description text"
    );
    for (tool, pointers) in baseline().schema_divergence {
        for pointer in pointers {
            assert!(
                pointer.starts_with('/'),
                "the baseline records JSON pointers only, `{tool}` carries `{pointer}`"
            );
        }
    }
}
