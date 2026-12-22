use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::operands::inspects_paths;
use super::*;
use crate::parity::debt::{CHECKS_PINS, Note, assert_notes};
use crate::parity::figures::{Figures, assert_figures};
use crate::parity::pinned_interpreter;
use crate::parity::replay::{
    Class, Entry, PatternDivergence, Tally, differences, entries, pinned_reference, repository,
};
use crate::parity::sensitivity::{Blind, Operator};
use crate::platform::parse_policy_path;
use crate::policy::{PermissionScope, path_grant_pattern_matches};
use crate::tools::config::{ToolConfigResolver, shell_read_only_commands};

const CAPTURE_SCRIPT: &str = "scripts/parity/shell_policy.py";
const CORPUS_RELATIVE: &str = "tests/shell-policy/policy.json";
const CORPUS_SCHEMA_VERSION: u32 = 5;

const STRICTER_THAN_THE_REFERENCE: [&str; 0] = [];

const STRICTER_DECISION: &str = "A shell resolution asks where the reference grants";

struct Stricter(&'static str);

impl Entry for Stricter {
    fn covers(&self, scenario: &str, pointer: &str) -> bool {
        scenario == self.0 && pointer == "/permission"
    }

    fn label(&self) -> String {
        format!("stricter {}", self.0)
    }

    fn count(&self) -> usize {
        1
    }

    fn row(&self) -> &str {
        SHELL_ROW
    }

    fn class(&self) -> Class {
        Class::Accepted(STRICTER_DECISION)
    }

    fn admit(&self, reference: Option<&Value>, port: Option<&Value>) -> Result<(), String> {
        if reference.and_then(Value::as_str) == Some("always")
            && port.and_then(Value::as_str) == Some("ask")
        {
            Ok(())
        } else {
            Err("a stricter entry admits `always` upstream and `ask` here only".to_owned())
        }
    }
}

const UNSCOPED_LABEL: &str = "the whole-command requirement for scope-invalidating syntax \
     carries this port's own wording where the reference prints its approval label \
     (ShellPermissionAnalysis.approval_label in _shell_permission_analysis.py, \
     BashTool.resolve_permission in bash.py)";

const SHELL_WORDING: &str = "A shell approval names scope-invalidating syntax in this port's words";

const SHELL_ROW: &str = "6";

const fn label_divergence(command: &'static str, pointer: &'static str) -> PatternDivergence {
    PatternDivergence {
        scenario: command,
        pointer,
        count: 1,
        row: SHELL_ROW,
        class: Class::Accepted(SHELL_WORDING),
        reason: UNSCOPED_LABEL,
    }
}

const REQUIREMENT_DIVERGENCES: &[PatternDivergence] = &[
    label_divergence("python3 <<'EOF'\nprint(1)\nEOF", "/requirements/0/label"),
    label_divergence("cat file.txt > out.txt", "/requirements/0/label"),
    label_divergence("cat 'unterminated", "/requirements/0/label"),
    label_divergence(
        "find . -exec rm {} ; && find . -exec rm {} ;",
        "/requirements/1/label",
    ),
    label_divergence("git $SUB", "/requirements/0/label"),
    label_divergence("sudo $CMD", "/requirements/0/label"),
    label_divergence("git log $REF", "/requirements/0/label"),
    label_divergence("HOME=/x git status", "/requirements/0/label"),
    label_divergence("ls >&file", "/requirements/0/label"),
    label_divergence("cat <<< text", "/requirements/0/label"),
    label_divergence("=ls", "/requirements/0/label"),
    label_divergence("f() { ls; }", "/requirements/0/label"),
    label_divergence("ls \\\n -la", "/requirements/0/label"),
    label_divergence("[[ -n $FOO ]]", "/requirements/0/label"),
    label_divergence("npm run $TASK", "/requirements/0/label"),
    label_divergence("cargo $CMD", "/requirements/0/label"),
];

const REQUIREMENT_NOTES: &[Note] = &[Note {
    scenarios: &["git diff --no-index /etc/passwd /dev/null"],
    pointers: &["/requirements/*/*", "/requirements/*"],
    reason: STREAM_DEVICES_ARE_NOT_FILES,
}];

const WINDOWS_GRAMMAR_NOTES: &[Note] = &[
    Note {
        scenarios: &[
            "commands/cmd 2>&1 | more",
            "commands/Get-Content x *>&1",
            "commands/type > out.txt",
            "commands/echo a > $null",
            "commands/echo a > NUL",
            "commands/echo a 2> 'err log.txt'",
            "commands/echo a >> C:\\logs\\x.txt",
            "commands/echo a >&2",
            "commands/echo a >`\"q`\" x",
        ],
        pointers: &["/parts/*/**"],
        reason: "the reference lexes a redirection operator and its target out of the \
                 arguments (`_Lexer._redirect`, `split_powershell_arguments` in \
                 _powershell_lexer.py), so neither reaches the tokens or the match forms \
                 `_windows_command_match_forms` builds from them; this port keeps both as \
                 arguments",
    },
    Note {
        scenarios: &["commands/Invoke-Command { Remove-Item x; ls }"],
        pointers: &["/parts/*/**"],
        reason: "the reference reads a braced script block as one argument \
                 (`_Lexer._group` in _powershell_lexer.py), where this port splits it on \
                 whitespace into six",
    },
    Note {
        scenarios: &["commands/(Get-Item a).Name"],
        pointers: &["/parts/*/**"],
        reason: "the reference reads a parenthesized expression as one argument and the \
                 member access after it as the next (`_Lexer._group`), so the command name \
                 is the whole group; this port splits inside the parentheses",
    },
    Note {
        scenarios: &["commands/echo `& not a separator"],
        pointers: &["/parts/*/**"],
        reason: "the reference resolves a backtick escape inside an argument \
                 (`_Lexer._backtick`), so the escaped ampersand reads as `&`; this port \
                 keeps the backtick in the token and in the match forms",
    },
    Note {
        scenarios: &["commands/echo a ^& b"],
        pointers: &["/parts/*/**", "/parts/*"],
        reason: CARET_IS_NOT_AN_ESCAPE,
    },
    Note {
        scenarios: &["commands/@{a=1}; ${x}"],
        pointers: &["/parts/*"],
        reason: "the reference also lists the statement inside a hash literal as a part \
                 of its own (`_Lexer._record_subexpressions`, `split_powershell_commands`), \
                 so `a=1` is a third part; this port keeps it inside the literal",
    },
];

const STREAM_DEVICES_ARE_NOT_FILES: &str = "since 3.0 the reference reads the null device and \
     the standard streams (`/dev/null`, `/dev/stdin`, `/dev/stdout`, `/dev/stderr`, \
     `/dev/fd/<n>`) as streams rather than files (`is_stream_device_path` in \
     vibe/core/tools/utils.py), so `/dev/null` raises no outside-directory requirement and \
     only `/etc/passwd` does; this port still asks for both, so its first requirement names \
     `/dev/null` and it raises a second";

fn repository_key(case: &RepositoryCase) -> String {
    format!("{}: {}", case.fixture, case.command)
}

fn grant_key(case: &GrantCase) -> String {
    format!(
        "{} {:?}: {} (cwd {:?})",
        case.resolver, case.allowlist, case.command, case.cwd
    )
}

fn managed_key(case: &ManagedCase) -> String {
    format!(
        "{} (cwd {:?}, shell {:?}, env {:?})",
        case.command, case.cwd, case.shell, case.env
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    reference: Reference,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    counts: Counts,
    command_sets: CommandSets,
    extraction: Vec<ExtractionCase>,
    outside_paths: Vec<OutsideCase>,
    resolutions: Vec<ResolutionCase>,
    repository_resolutions: Vec<RepositoryCase>,
    managed_resolutions: Vec<ManagedCase>,
    windows_grammar: WindowsGrammar,
    allowlist_grants: Vec<GrantCase>,
    path_grant_matches: Vec<GrantMatchCase>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    commit: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Counts {
    extraction_cases: usize,
    outside_path_cases: usize,
    resolution_cases: usize,
    repository_cases: usize,
    managed_cases: usize,
    windows_grammar_cases: usize,
    allowlist_grant_cases: usize,
    path_grant_match_cases: usize,
    path_commands: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommandSets {
    path_commands: Vec<String>,
    mutating_path_commands: Vec<String>,
    find_execution_predicates: Vec<String>,
    read_only_commands: Vec<String>,
    allowlist: Vec<String>,
    path_commands_cover_readers: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractionCase {
    command: String,
    segments: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutsideCase {
    command: String,
    paths: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GrantCase {
    resolver: String,
    allowlist: Vec<String>,
    command: String,
    cwd: Option<String>,
    permission: Option<String>,
    #[serde(default)]
    #[expect(dead_code, reason = "the reason text itself is reference prose")]
    has_reason: bool,
    #[serde(default)]
    requirements: Vec<Requirement>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantMatchCase {
    path: String,
    pattern: String,
    matches: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolutionCase {
    command: String,
    permission: Option<String>,
    #[serde(default)]
    #[expect(dead_code, reason = "the reason text itself is reference prose")]
    has_reason: bool,
    #[serde(default)]
    requirements: Vec<Requirement>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepositoryCase {
    fixture: String,
    command: String,
    permission: Option<String>,
    #[serde(default)]
    #[expect(dead_code, reason = "the reason text itself is reference prose")]
    has_reason: bool,
    #[serde(default)]
    requirements: Vec<Requirement>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManagedCase {
    command: String,
    cwd: Option<String>,
    shell: Option<String>,
    env: Vec<String>,
    permission: Option<String>,
    #[serde(default)]
    #[expect(dead_code, reason = "the reason text itself is reference prose")]
    has_reason: bool,
    #[serde(default)]
    requirements: Vec<Requirement>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowsGrammar {
    commands: Vec<WindowsCommand>,
    patterns: Vec<WindowsPattern>,
    expansions: Vec<WindowsExpansion>,
    tokens: Vec<WindowsToken>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowsCommand {
    command: String,
    parts: Vec<WindowsPart>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WindowsPart {
    part: String,
    tokens: Vec<String>,
    forms: Vec<String>,
    forms_without_basename: Vec<String>,
    command_name: Option<String>,
    file_redirections: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowsPattern {
    pattern: String,
    forms: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowsExpansion {
    token: String,
    value: String,
    unresolved: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WindowsToken {
    token: String,
    option: bool,
    path: bool,
    attached_value: Option<String>,
}

const WINDOWS_EXPANSION_ENVIRONMENT: [(&str, &str); 2] = [
    ("USERPROFILE", "C:\\Users\\me"),
    ("AppData", "C:\\Users\\me\\AppData\\Roaming"),
];

const REPOSITORY_FIXTURES: [(&str, &str); 8] = [
    ("plain", "[core]\n\tbare = false\n"),
    ("pager", "[core]\n\tpager = less\n"),
    ("pager-off", "[core]\n\tpager = off\n"),
    ("include", "[include]\n\tpath = other.config\n"),
    ("log-pager", "[pager]\n\tlog = cat\n"),
    ("fsmonitor", "[core]\n\tfsmonitor\n"),
    ("diff-driver", "[diff \"x\"]\n\ttextconv = cat\n"),
    ("gpg", "[gpg]\n\tprogram = gpg2\n"),
];

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Requirement {
    scope: String,
    invocation_pattern: String,
    session_pattern: String,
    label: Label,
    path_scope_root: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
enum Label {
    Verbatim(String),
    Described(Described),
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Described {
    prose: usize,
    sha256: String,
}

impl Label {
    fn committed(label: &str, invocation_pattern: &str, session_pattern: &str) -> Self {
        if label == invocation_pattern || label == session_pattern {
            return Self::Verbatim(label.to_owned());
        }
        Self::Described(Described {
            prose: label.chars().count(),
            sha256: crate::text::sha256_hex(label.as_bytes()),
        })
    }
}

fn corpus_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(CORPUS_RELATIVE)
}

fn corpus_text() -> String {
    let path = corpus_path();
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("shell policy corpus at {}: {error}", path.display()))
}

fn corpus() -> Corpus {
    let path = corpus_path();
    let raw = corpus_text();
    let corpus: Corpus = serde_json::from_str(&raw)
        .unwrap_or_else(|error| panic!("shell policy corpus at {}: {error}", path.display()));
    assert_eq!(
        corpus.schema_version, CORPUS_SCHEMA_VERSION,
        "the corpus layout moved; update this runner with the capture script"
    );
    assert!(
        crate::parity::is_pin_commit(&corpus.reference.commit),
        "the corpus was captured from another commit than the pin"
    );
    corpus
}

fn posix_lists() -> ShellCommandLists {
    ShellCommandLists::from_config(
        &ToolConfigResolver::new()
            .with_posix_shell(true)
            .view("bash"),
    )
}

fn wire_scope(scope: PermissionScope) -> String {
    serde_json::to_value(scope)
        .ok()
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .expect("a scope serializes as a string")
}

const CORPUS_LISTED: &str = "crates/vibe-core/tests/shell-policy/policy.json";
const WINDOWS_GRAMMAR: &str = "shell policy parity (windows grammar):";

fn shell_figures(family: &str, conformant: usize, total: usize) {
    assert_figures(
        &format!("shell policy parity ({family}):"),
        CORPUS_LISTED,
        Figures {
            conformant,
            total,
            ..Figures::default()
        },
        serde_json::json!({}),
    );
}

#[test]
fn every_extraction_matches_the_reference() {
    let corpus = corpus();
    assert_eq!(corpus.extraction.len(), corpus.counts.extraction_cases);
    let mut conforming = 0_usize;
    for case in &corpus.extraction {
        assert_eq!(
            extract_commands(&case.command),
            case.segments,
            "`{}` extracts differently here",
            case.command.escape_debug()
        );
        conforming += 1;
    }
    eprintln!(
        "shell policy: extraction {conforming}/{}",
        corpus.counts.extraction_cases
    );
    shell_figures("extraction", conforming, corpus.counts.extraction_cases);
}

#[test]
fn the_path_inspecting_set_is_the_reference_set() {
    let corpus = corpus();
    let sets = &corpus.command_sets;
    assert_eq!(sets.path_commands.len(), corpus.counts.path_commands);
    assert!(
        sets.path_commands_cover_readers,
        "the reference set stopped covering its own readers"
    );

    let missing = sets
        .path_commands
        .iter()
        .filter(|program| !inspects_paths(program))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "commands the reference inspects and this port does not: {missing:?}"
    );

    let reference = sets.path_commands.iter().cloned().collect::<BTreeSet<_>>();
    let ported = sets
        .mutating_path_commands
        .iter()
        .cloned()
        .chain(
            shell_read_only_commands(true)
                .iter()
                .map(|program| (*program).to_owned()),
        )
        .collect::<BTreeSet<_>>();
    assert_eq!(ported, reference, "the inspected set diverged");

    assert_eq!(
        sets.read_only_commands,
        shell_read_only_commands(true)
            .iter()
            .map(|program| (*program).to_owned())
            .collect::<Vec<_>>(),
        "the read-only command list diverged"
    );
    assert_eq!(
        sets.allowlist,
        posix_lists().allowlist,
        "the default allowlist diverged"
    );
    assert_eq!(
        sets.find_execution_predicates,
        FIND_EXECUTION_PREDICATES
            .iter()
            .map(|predicate| (*predicate).to_owned())
            .collect::<Vec<_>>(),
        "the find execution predicates diverged"
    );
    eprintln!(
        "shell policy: path commands {}/{}, 0 missing, 0 invented",
        ported.len(),
        corpus.counts.path_commands
    );
    shell_figures("path commands", ported.len(), corpus.counts.path_commands);
}

struct OperandWorkspace {
    _root: tempfile::TempDir,
    workdir: PathBuf,
    outside: PathBuf,
    scratchpad: PathBuf,
}

impl OperandWorkspace {
    fn build() -> Self {
        let root = if cfg!(windows) {
            let temporary = std::env::temp_dir();
            let drive = temporary.ancestors().last().unwrap_or(&temporary);
            tempfile::tempdir_in(drive)
        } else {
            tempfile::tempdir()
        }
        .expect("operand root");
        let workdir = root.path().join("workspace");
        let outside = root.path().join("elsewhere");
        let scratchpad = workdir.join(".vibe").join("scratchpad");
        fs::create_dir_all(outside.join("nested")).expect("outside tree");
        fs::create_dir_all(outside.join("approved")).expect("approved directory");
        fs::create_dir_all(workdir.join("nested")).expect("nested workdir");
        fs::create_dir_all(&scratchpad).expect("scratchpad");
        fs::write(workdir.join("inside.txt"), "inside").expect("inside file");
        fs::write(outside.join("secret.txt"), "secret").expect("outside file");
        fs::write(outside.join("nested").join("secret.txt"), "secret").expect("nested file");
        fs::write(scratchpad.join("note.txt"), "note").expect("scratchpad file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, workdir.join("escape")).expect("escape link");
            symlink(
                outside.join("nested"),
                outside.join("approved").join("link"),
            )
            .expect("approved link");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_dir;
            symlink_dir(&outside, workdir.join("escape")).expect("escape link");
            symlink_dir(
                outside.join("nested"),
                outside.join("approved").join("link"),
            )
            .expect("approved link");
        }
        Self {
            _root: root,
            workdir,
            outside,
            scratchpad,
        }
    }

    fn placeholders(&self) -> Vec<(&'static str, String)> {
        let mut pairs = vec![
            ("<scratchpad>", canonical(&self.scratchpad)),
            ("<outside>", canonical(&self.outside)),
            ("<workdir>", canonical(&self.workdir)),
        ];
        if let Some(home) = crate::platform::user_home() {
            pairs.push(("<home>", canonical(&home)));
        }
        if cfg!(windows) {
            for (_, host) in &mut pairs {
                *host = host.replace('\\', "/");
            }
        }
        pairs.sort_by_key(|(_, host)| std::cmp::Reverse(host.len()));
        pairs
    }

    fn expand(&self, text: &str) -> String {
        let mut expanded = text.to_owned();
        for (placeholder, host) in self.placeholders() {
            expanded = expanded.replace(placeholder, &host);
        }
        expanded
    }

    fn normalize(&self, text: &str) -> String {
        let mut normalized = text.to_owned();
        for (placeholder, host) in self.placeholders() {
            normalized = normalized.replace(&host, placeholder);
            if cfg!(windows) {
                let native = host.replace('/', "\\");
                for spelling in [native.to_lowercase(), native, host.to_lowercase()] {
                    normalized = normalized.replace(&spelling, placeholder);
                }
            }
        }
        if cfg!(windows) {
            normalized = fold_placeholder_separators(&normalized);
        }
        normalized
    }

    fn context(&self) -> ShellPolicyContext {
        let platform = if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Posix
        };
        ShellPolicyContext::new(
            platform,
            parse_policy_path(platform, &canonical(&self.workdir)).expect("workdir"),
        )
        .with_scratchpad(Some(self.scratchpad.clone()))
    }
}

fn replay_flavor() -> ShellFlavor {
    if cfg!(windows) {
        ShellFlavor::GitBash
    } else {
        ShellFlavor::Posix
    }
}

fn fold_placeholder_separators(text: &str) -> String {
    let drive = |path: Option<std::path::PathBuf>| {
        path.and_then(|path| {
            path.to_str()
                .and_then(|path| path.get(..3))
                .map(str::to_owned)
        })
        .unwrap_or_default()
    };
    let mut drives = vec![
        drive(std::env::current_dir().ok()),
        drive(Some(std::env::temp_dir())),
    ];
    drives.retain(|drive| !drive.is_empty());
    drives.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    let mut text = text.to_owned();
    for drive in &drives {
        text = text.replace(drive, "/").replace(&drive.to_lowercase(), "/");
    }
    let mut folded = String::with_capacity(text.len());
    let mut in_path = false;
    for character in text.chars() {
        if character == '/' {
            in_path = true;
        }
        match character {
            '>' => {
                in_path = ["<scratchpad", "<outside", "<workdir", "<home"]
                    .iter()
                    .any(|opening| folded.ends_with(opening));
            }
            ' ' | ')' | ']' | '|' | '\'' | '"' | '\n' | '<' => in_path = false,
            '\\' if in_path => {
                folded.push('/');
                continue;
            }
            _ => {}
        }
        folded.push(character);
    }
    folded
}

fn canonical(path: &Path) -> String {
    crate::platform::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[test]
fn every_escaping_operand_matches_the_reference() {
    let corpus = corpus();
    assert_eq!(corpus.outside_paths.len(), corpus.counts.outside_path_cases);
    let workspace = OperandWorkspace::build();
    let context = workspace.context();
    let lists = posix_lists();

    for case in &corpus.outside_paths {
        let command = workspace.expand(&case.command);
        let analysis = analyze_shell(replay_flavor(), &command, &context, &lists);
        let reached = analysis
            .requirements
            .iter()
            .filter(|requirement| requirement.scope == PermissionScope::OutsideDirectory)
            .map(|requirement| workspace.normalize(&requirement.invocation_pattern))
            .collect::<Vec<_>>();
        assert_eq!(
            reached, case.paths,
            "`{}` reaches different paths here",
            case.command
        );
    }
    eprintln!(
        "shell policy: escaping operands {}/{}",
        corpus.outside_paths.len(),
        corpus.counts.outside_path_cases
    );
    shell_figures(
        "escaping operands",
        corpus.outside_paths.len(),
        corpus.counts.outside_path_cases,
    );
}

const REQUIREMENT_FIELDS: [&str; 5] = [
    "scope",
    "invocationPattern",
    "sessionPattern",
    "label",
    "pathScopeRoot",
];

fn resolution(permission: &str, requirements: &[Requirement]) -> Value {
    json!({
        "permission": permission,
        "requirements": serde_json::to_value(requirements).expect("a requirement serializes"),
    })
}

fn keys_of(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_object()
        .into_iter()
        .flat_map(|object| object.keys().map(String::as_str))
}

fn resolution_differences(reference: &Value, port: &Value) -> Vec<String> {
    if !(reference.is_object() && port.is_object()) {
        return if reference == port {
            Vec::new()
        } else {
            vec![String::new()]
        };
    }
    if reference.get("permission") != port.get("permission") {
        return vec!["/permission".to_owned()];
    }
    let mut found = Vec::new();
    let keys: BTreeSet<&str> = keys_of(reference).chain(keys_of(port)).collect();
    for key in keys {
        match (key, reference.get(key), port.get(key)) {
            ("permission", ..) => {}
            ("requirements", Some(Value::Array(upstream)), Some(Value::Array(raised))) => {
                let shared = raised.len().min(upstream.len());
                for index in shared..raised.len().max(upstream.len()) {
                    found.push(format!("/requirements/{index}"));
                }
                for (index, (there, here)) in upstream.iter().zip(raised).enumerate() {
                    if !(there.is_object() && here.is_object()) {
                        if there != here {
                            found.push(format!("/requirements/{index}"));
                        }
                        continue;
                    }
                    let fields: BTreeSet<&str> = REQUIREMENT_FIELDS
                        .into_iter()
                        .chain(keys_of(there))
                        .chain(keys_of(here))
                        .collect();
                    for field in fields {
                        if there.get(field) != here.get(field) {
                            found.push(format!("/requirements/{index}/{field}"));
                        }
                    }
                }
            }
            (_, left, right) if left != right => found.push(format!("/{key}")),
            _ => {}
        }
    }
    found
}

type ResolutionUnit = (String, Value, Value);

fn resolution_unit(
    key: String,
    analysis: &ShellAnalysis,
    permission: Option<&str>,
    requirements: &[Requirement],
    lists: &ShellCommandLists,
    workspace: &OperandWorkspace,
) -> ResolutionUnit {
    let expected = permission.map_or_else(|| permission_wire(lists.permission), ToOwned::to_owned);
    let raised = analysis
        .requirements
        .iter()
        .map(|requirement| {
            let invocation_pattern = workspace.normalize(&requirement.invocation_pattern);
            let session_pattern = workspace.normalize(&requirement.session_pattern);
            Requirement {
                scope: wire_scope(requirement.scope),
                label: Label::committed(
                    &workspace.normalize(&requirement.label),
                    &invocation_pattern,
                    &session_pattern,
                ),
                invocation_pattern,
                session_pattern,
                path_scope_root: requirement
                    .path_scope_root
                    .as_deref()
                    .map(|root| workspace.normalize(root)),
            }
        })
        .collect::<Vec<_>>();
    (
        key,
        resolution(&expected, requirements),
        resolution(&permission_wire(analysis.mode), &raised),
    )
}

fn settle_resolutions(family: &str, units: &[ResolutionUnit]) {
    let keys: BTreeSet<&str> = units.iter().map(|(key, ..)| key.as_str()).collect();
    let stricter: Vec<Stricter> = STRICTER_THAN_THE_REFERENCE
        .into_iter()
        .filter(|command| keys.contains(command))
        .map(Stricter)
        .collect();
    let requirements = REQUIREMENT_DIVERGENCES
        .iter()
        .filter(|entry| keys.contains(entry.scenario));
    let ledger = entries(&stricter).chain(requirements.map(|entry| entry as &dyn Entry));
    let corpus = corpus_text();
    let mut tally = Tally::new(&corpus, ledger);
    tally.differ(resolution_differences);
    for (key, reference, port) in units {
        let found = resolution_differences(reference, port);
        tally.record(key, reference, port, found);
    }
    tally.conclude(&format!("shell policy parity ({family}):"));
}

#[test]
fn every_requirement_ledger_entry_names_a_corpus_case() {
    let corpus = corpus();
    let keys = corpus
        .resolutions
        .iter()
        .map(|case| case.command.clone())
        .chain(corpus.repository_resolutions.iter().map(repository_key))
        .chain(corpus.managed_resolutions.iter().map(managed_key))
        .chain(corpus.allowlist_grants.iter().map(grant_key))
        .collect::<BTreeSet<_>>();
    let orphans = REQUIREMENT_DIVERGENCES
        .iter()
        .map(|entry| entry.scenario)
        .chain(STRICTER_THAN_THE_REFERENCE)
        .filter(|key| !keys.contains(*key))
        .collect::<Vec<_>>();
    assert!(
        orphans.is_empty(),
        "ledger entries naming no corpus case: {orphans:?}"
    );
    eprintln!(
        "shell policy: {} requirement fields ledgered",
        REQUIREMENT_DIVERGENCES.len()
    );
}

#[test]
fn every_resolution_matches_the_reference() {
    crate::parity::manifest::assert_corpus("crates/vibe-core/tests/shell-policy/policy.json");
    let corpus = corpus();
    assert_eq!(corpus.resolutions.len(), corpus.counts.resolution_cases);
    let workspace = OperandWorkspace::build();
    let context = workspace.context();
    let lists = posix_lists();
    let mut units = Vec::new();
    for case in &corpus.resolutions {
        let command = workspace.expand(&case.command);
        let analysis = analyze_shell(replay_flavor(), &command, &context, &lists);
        units.push(resolution_unit(
            case.command.clone(),
            &analysis,
            case.permission.as_deref(),
            &case.requirements,
            &lists,
            &workspace,
        ));
    }
    settle_resolutions("resolutions", &units);
}

#[test]
fn every_repository_resolution_matches_the_reference() {
    let corpus = corpus();
    assert_eq!(
        corpus.repository_resolutions.len(),
        corpus.counts.repository_cases
    );
    let lists = posix_lists();
    let mut units = Vec::new();
    for (fixture, config) in REPOSITORY_FIXTURES {
        let workspace = OperandWorkspace::build();
        fs::create_dir_all(workspace.workdir.join(".git")).expect("git directory");
        fs::write(workspace.workdir.join(".git").join("config"), config).expect("git config");
        let context = workspace.context();
        for case in corpus
            .repository_resolutions
            .iter()
            .filter(|case| case.fixture == fixture)
        {
            let command = workspace.expand(&case.command);
            let analysis = analyze_shell(replay_flavor(), &command, &context, &lists);
            units.push(resolution_unit(
                repository_key(case),
                &analysis,
                case.permission.as_deref(),
                &case.requirements,
                &lists,
                &workspace,
            ));
        }
    }
    assert!(
        corpus
            .repository_resolutions
            .iter()
            .all(|case| REPOSITORY_FIXTURES
                .iter()
                .any(|(name, _)| *name == case.fixture)),
        "the corpus names a repository fixture this runner does not write"
    );
    settle_resolutions("repository resolutions", &units);
}

#[test]
fn every_managed_resolution_matches_the_reference() {
    let corpus = corpus();
    assert_eq!(
        corpus.managed_resolutions.len(),
        corpus.counts.managed_cases
    );
    let workspace = OperandWorkspace::build();
    let lists = posix_lists();
    let mut units = Vec::new();
    for case in &corpus.managed_resolutions {
        let cwd = case.cwd.as_deref().map(|cwd| workspace.expand(cwd));
        let context = workspace.context().managed(
            replay_flavor(),
            cwd.as_deref(),
            override_requirements(case.shell.as_deref(), &case.env),
        );
        let analysis = analyze_shell(replay_flavor(), &case.command, &context, &lists);
        units.push(resolution_unit(
            managed_key(case),
            &analysis,
            case.permission.as_deref(),
            &case.requirements,
            &lists,
            &workspace,
        ));
    }
    settle_resolutions("managed resolutions", &units);
}

#[test]
fn every_allowlist_grant_resolution_matches_the_reference() {
    let corpus = corpus();
    assert_eq!(
        corpus.allowlist_grants.len(),
        corpus.counts.allowlist_grant_cases
    );
    let workspace = OperandWorkspace::build();
    let mut units = Vec::new();
    for case in &corpus.allowlist_grants {
        let mut lists = posix_lists();
        lists.allowlist = case
            .allowlist
            .iter()
            .map(|entry| workspace.expand(entry))
            .collect();
        let command = workspace.expand(&case.command);
        let context = match case.resolver.as_str() {
            "legacy" => workspace.context(),
            "managed" => {
                let cwd = case.cwd.as_deref().map(|cwd| workspace.expand(cwd));
                workspace
                    .context()
                    .managed(replay_flavor(), cwd.as_deref(), Vec::new())
            }
            other => panic!("unknown resolver {other}"),
        };
        let analysis = analyze_shell(replay_flavor(), &command, &context, &lists);
        units.push(resolution_unit(
            grant_key(case),
            &analysis,
            case.permission.as_deref(),
            &case.requirements,
            &lists,
            &workspace,
        ));
    }
    settle_resolutions("allowlist grants", &units);
}

#[test]
fn every_path_grant_verdict_matches_the_reference() {
    let corpus = corpus();
    assert_eq!(
        corpus.path_grant_matches.len(),
        corpus.counts.path_grant_match_cases
    );
    let differing = corpus
        .path_grant_matches
        .iter()
        .filter(|case| path_grant_pattern_matches(&case.path, &case.pattern) != case.matches)
        .map(|case| {
            format!(
                "{} against {}: {} upstream",
                case.path, case.pattern, case.matches
            )
        })
        .collect::<Vec<_>>();
    assert!(
        differing.is_empty(),
        "path grant verdicts differ: {differing:#?}"
    );
    eprintln!(
        "shell policy: path grant verdicts {}/{}",
        corpus.path_grant_matches.len(),
        corpus.counts.path_grant_match_cases
    );
    shell_figures(
        "path grant verdicts",
        corpus.path_grant_matches.len(),
        corpus.counts.path_grant_match_cases,
    );
}

const CARET_IS_NOT_AN_ESCAPE: &str = "a caret escapes nothing in PowerShell, so the reference \
                                      ends the part at the ampersand after it and reads `b` \
                                      as a second command (`_ARGUMENT_BREAKS` in \
                                      _powershell_lexer.py); this port treats `^&` as an \
                                      escaped character and keeps one part";

type GrammarUnit = (String, serde_json::Value, serde_json::Value);

fn windows_grammar_units(grammar: &WindowsGrammar) -> Vec<GrammarUnit> {
    use super::windows;
    let mut units = Vec::new();
    for case in &grammar.commands {
        let parts = windows::split_command_parts(&case.command)
            .into_iter()
            .map(|part| {
                let tokens = windows::split_command_tokens(&part);
                WindowsPart {
                    command_name: (!tokens.is_empty()).then(|| {
                        windows::windows_command_name(&windows::invoked_command(&tokens).0)
                    }),
                    forms: windows::command_match_forms(&part, true),
                    forms_without_basename: windows::command_match_forms(&part, false),
                    file_redirections: windows::file_redirection_targets(&part),
                    tokens,
                    part,
                }
            })
            .collect::<Vec<_>>();
        units.push((
            format!("commands/{}", case.command),
            serde_json::json!({ "parts": case.parts }),
            serde_json::json!({ "parts": parts }),
        ));
    }
    for case in &grammar.patterns {
        units.push((
            format!("patterns/{}", case.pattern),
            serde_json::json!({ "forms": case.forms }),
            serde_json::json!({ "forms": windows::policy_pattern_forms(&case.pattern) }),
        ));
    }
    let environment = WINDOWS_EXPANSION_ENVIRONMENT
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect::<Vec<_>>();
    let home = crate::platform::user_home()
        .map(|home| home.display().to_string())
        .unwrap_or_default();
    for case in &grammar.expansions {
        let (value, unresolved) =
            windows::expand_powershell_path(&case.token, "C:\\work", &environment);
        let value = if home.is_empty() {
            value
        } else {
            value.replace(&home, "<home>")
        };
        units.push((
            format!("expansions/{}", case.token),
            serde_json::json!({ "value": case.value, "unresolved": case.unresolved }),
            serde_json::json!({ "value": value, "unresolved": unresolved }),
        ));
    }
    for case in &grammar.tokens {
        units.push((
            format!("tokens/{}", case.token),
            serde_json::json!({
                "option": case.option,
                "path": case.path,
                "attachedValue": case.attached_value,
            }),
            serde_json::json!({
                "option": windows::looks_like_option(&case.token),
                "path": windows::looks_like_path(&case.token),
                "attachedValue": windows::attached_parameter_value(&case.token),
            }),
        ));
    }
    units
}

const WINDOWS_GRAMMAR_BLIND: &[Blind] = &[Blind {
    operator: Operator::DropElement,
    reason: "a token dropped from a command whose `/parts/*/**` subtree the measured debt \
             already holds shifts the tokens after it onto pointers the same debt group \
             covers, and on a host that checks no debt pin the group's count stays what it \
             was, so the drop reads as the difference it already counted",
}];

#[test]
fn every_windows_grammar_answer_matches_the_reference() {
    let corpus = corpus();
    let grammar = &corpus.windows_grammar;
    assert_eq!(grammar.commands.len(), corpus.counts.windows_grammar_cases);
    let units = windows_grammar_units(grammar);
    eprintln!(
        "shell policy: windows grammar {} commands, {} patterns, {} expansions, {} tokens",
        grammar.commands.len(),
        grammar.patterns.len(),
        grammar.expansions.len(),
        grammar.tokens.len()
    );
    let corpus = corpus_text();
    let mut tally = Tally::new(&corpus, []);
    if !CHECKS_PINS {
        tally.blind(WINDOWS_GRAMMAR_BLIND);
    }
    for (scenario, reference, port) in &units {
        tally.record(scenario, reference, port, differences(reference, port));
    }
    tally.conclude(WINDOWS_GRAMMAR);
}

fn permission_wire(mode: PermissionMode) -> String {
    match mode {
        PermissionMode::Never => "never".to_owned(),
        PermissionMode::Ask => "ask".to_owned(),
        PermissionMode::Always => "always".to_owned(),
    }
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    let Some(root) = pinned_reference("shell policy") else {
        return;
    };
    let Some(interpreter) = pinned_interpreter(&root) else {
        eprintln!("skipping the live shell-policy probe: no reference interpreter");
        return;
    };
    let workspace = repository();
    let temporary = tempfile::tempdir().expect("temporary root");
    let captured = temporary.path().join("policy.json");
    let output = Command::new(&interpreter)
        .arg(workspace.join(CAPTURE_SCRIPT))
        .arg("--reference")
        .arg(&root)
        .arg("--output")
        .arg(&captured)
        .output()
        .expect("the capture script runs");
    assert!(
        output.status.success(),
        "{CAPTURE_SCRIPT} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recaptured = fs::read_to_string(&captured).expect("captured corpus reads");
    let committed = fs::read_to_string(corpus_path()).expect("committed corpus reads");
    assert_eq!(
        recaptured.replace("\r\n", "\n"),
        committed.replace("\r\n", "\n"),
        "the committed corpus no longer matches the pinned reference; rerun {CAPTURE_SCRIPT}"
    );
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(CORPUS_LISTED, REQUIREMENT_NOTES);
    assert_notes(CORPUS_LISTED, WINDOWS_GRAMMAR_NOTES);
}
