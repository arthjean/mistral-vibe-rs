use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::extensions::{DiscoveryRoots, SkillDefinition, discover_extensions};
use crate::parity::debt::{Note, assert_notes};
use crate::parity::is_pin_commit;
use crate::parity::replay::{
    Capture, Class, PatternDivergence, Tally, entries, nested_differences, pinned_reference,
};
use crate::skills::builtins::builtin_skills;
use crate::skills::parser::{SkillParseErrorKind, parse_skill_markdown};
use crate::skills::registry::manifest::{ManifestEntry, ManifestVersion, SkillManifest};
use crate::skills::registry::models::RegistrySkillItem;
use crate::skills::schema::SkillMetadata;
use crate::skills::{
    SearchInputs, SkillDiscovery, SkillScope, SkillSource, apply_filters, search_paths,
    skill_summary,
};
use crate::text::hex_encode;

const CORPUS_RELATIVE: &str = "crates/vibe-core/tests/skills/corpus.json";
const CAPTURE_SCRIPT: &str = "scripts/parity/skills.py";
const CORPUS_SCHEMA_VERSION: u32 = 2;
const MINIMUM_SCENARIOS: usize = 120;

const BUILTINS_SEEDED: &str = "v3 ships its builtin skills as the packaged `vibe` plugin, \
     named `vibe:<skill>` (vibe/plugins/builtins/vibe/, resolved by vibe/app_server/_plugins.py), \
     and `SkillManager` seeds and reserves none, while this port still seeds `vibe` and \
     `skill-creator` under bare names into every catalog it discovers";

const DEBT_NOTES: &[Note] = &[
    Note {
        scenarios: &["metadata/compatibility-501-chars"],
        pointers: &["/verdict"],
        reason: "v3 dropped the 500-character bound on `compatibility` \
                 (vibe/core/skills/models.py), and this port still refuses a longer value",
    },
    Note {
        scenarios: &["discovery/*"],
        pointers: &["/catalog"],
        reason: BUILTINS_SEEDED,
    },
    Note {
        scenarios: &["filtering/*"],
        pointers: &["/kept"],
        reason: BUILTINS_SEEDED,
    },
    Note {
        scenarios: &["loading/invalid-policy-on-reserved-name"],
        pointers: &["/published"],
        reason: "v3 reserves no builtin name, so a configured skill named `vibe` loads \
                 (vibe/core/skills/manager.py), and this port still withholds it behind its \
                 seeded builtin",
    },
    Note {
        scenarios: &["lifecycle/*"],
        pointers: &["/session"],
        reason: BUILTINS_SEEDED,
    },
    Note {
        scenarios: &["builtins/count"],
        pointers: &["/count"],
        reason: BUILTINS_SEEDED,
    },
    Note {
        scenarios: &["builtins/vibe:*"],
        pointers: &["/present"],
        reason: BUILTINS_SEEDED,
    },
];

const LEDGER: &[PatternDivergence] = &[PatternDivergence {
    scenario: "store/fallbackDescription",
    pointer: "/digest",
    count: 1,
    row: "28",
    class: Class::Accepted("The registry store's fallback description"),
    reason: "the store's fallback description is reference-authored prose, so \
                 `vibe_core::skills::registry::store::fallback_description` is this port's own \
                 sentence for the same purpose; the recorded trees mask it as \
                 `{fallbackDescription}` on both sides, and the two digests stay unequal",
}];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    reference: Reference,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    builtins: Builtins,
    frontmatter: Vec<FrontmatterCase>,
    metadata: Vec<MetadataCase>,
    discovery: Vec<DiscoveryScenario>,
    filtering: Vec<FilteringCase>,
    projection: Vec<ProjectionCase>,
    store: StoreFamily,
    manifest: Vec<ManifestCase>,
    loading: Vec<super::skills_registry_parity_tests::LoadingCase>,
    installed_marks: Vec<super::skills_registry_parity_tests::MarksCase>,
    lifecycle: Vec<super::skills_registry_parity_tests::LifecycleCase>,
    sync: Vec<super::skills_registry_parity_tests::RegistryCase>,
    service: Vec<super::skills_registry_parity_tests::RegistryCase>,
    ledger: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reference {
    commit: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Builtins {
    count: usize,
    skills: Vec<BuiltinSkill>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BuiltinSkill {
    name: String,
    user_invocable: bool,
    has_path: bool,
    source: String,
    scope: String,
    description: Digested,
    prompt: Digested,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Digested {
    prose: usize,
    sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrontmatterCase {
    case: String,
    content: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    frontmatter: Option<Value>,
    #[serde(default)]
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MetadataCase {
    case: String,
    frontmatter: Value,
    accepted: bool,
    #[serde(default)]
    fields: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiscoveryScenario {
    case: String,
    #[serde(default)]
    cwd: Option<String>,
    skill_paths: Vec<String>,
    enabled_skills: Vec<String>,
    disabled_skills: Vec<String>,
    project_trusted: bool,
    symlinks: Vec<SymlinkSpec>,
    tree: BTreeMap<String, BTreeMap<String, String>>,
    search_paths: Vec<Vec<String>>,
    published: Vec<PublishedSkill>,
    issues: Vec<RecordedIssue>,
    custom_skills_count: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SymlinkSpec {
    link: String,
    target: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PublishedSkill {
    name: String,
    source: String,
    scope: String,
    root: Option<String>,
    rel_path: Option<String>,
    user_invocable: bool,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordedIssue {
    root: String,
    rel_path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FilteringCase {
    case: String,
    skills: Vec<String>,
    enabled_skills: Vec<String>,
    disabled_skills: Vec<String>,
    kept: Vec<String>,
    custom_skills_count: usize,
    #[expect(
        dead_code,
        reason = "proven by a behavior test rather than by the replay"
    )]
    withheld_lookup_misses: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectionCase {
    case: String,
    skill: Value,
    summary: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoreFamily {
    fallback_description: Digested,
    cases: Vec<StoreCase>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoreCase {
    case: String,
    op: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    version: Option<i64>,
    #[serde(default)]
    item: Option<Value>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    prior: Option<Vec<Value>>,
    #[serde(default)]
    fail_write: Option<bool>,
    #[serde(default)]
    active: Option<Vec<(String, i64)>>,
    #[serde(default)]
    recheck: Option<Vec<(String, i64)>>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    rel_path: Option<String>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    tree: Option<Value>,
    #[serde(default)]
    leftover_entries: Option<Vec<String>>,
    #[serde(default)]
    latest: Option<i64>,
    #[serde(default)]
    surviving: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManifestCase {
    case: String,
    #[serde(default)]
    version: Option<Value>,
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    default_version_applied: Option<Value>,
    #[serde(default)]
    skills: Option<Value>,
    #[serde(default)]
    removed_existing: Option<bool>,
    #[serde(default)]
    removed_missing: Option<bool>,
    #[serde(default)]
    toml: Option<String>,
    #[serde(default)]
    lossless: Option<bool>,
    #[serde(default)]
    created: Option<bool>,
    #[serde(default)]
    rel_path: Option<String>,
    #[serde(default)]
    #[expect(dead_code, reason = "the input labels are fixed by the scenario")]
    roots: Option<Vec<String>>,
    #[serde(default)]
    paths: Option<Value>,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

fn corpus() -> Corpus {
    let path = repo_root().join(CORPUS_RELATIVE);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()));
    let corpus: Corpus = serde_json::from_str(&raw).expect("the skills corpus parses");
    assert_eq!(
        corpus.schema_version, CORPUS_SCHEMA_VERSION,
        "the corpus layout moved; regenerate it with {CAPTURE_SCRIPT}"
    );
    assert!(
        is_pin_commit(&corpus.reference.commit),
        "the corpus was captured from an unpinned reference"
    );
    corpus
}

#[derive(Default)]
pub(super) struct Report {
    comparisons: Vec<Comparison>,
}

struct Comparison {
    scenario: String,
    field: String,
    expected: Value,
    actual: Value,
    equal: bool,
}

impl Report {
    pub(super) fn check<T: PartialEq + std::fmt::Debug + serde::Serialize>(
        &mut self,
        family: &str,
        case: &str,
        field: &str,
        expected: &T,
        actual: &T,
    ) {
        let value = |side: &T| serde_json::to_value(side).expect("a compared value serializes");
        let (reference, port) = (value(expected), value(actual));
        assert_eq!(
            expected == actual,
            reference == port,
            "{family}/{case}: {field} compares otherwise than what it serializes to: reference \
             {expected:?}, port {actual:?}"
        );
        self.comparisons.push(Comparison {
            scenario: format!("{family}/{case}"),
            field: field.to_owned(),
            expected: reference,
            actual: port,
            equal: expected == actual,
        });
    }
}

pub(super) fn settle(report: Report, family: &str) -> usize {
    let total = report.comparisons.len();
    let conformant = report
        .comparisons
        .iter()
        .filter(|comparison| comparison.equal)
        .count();
    println!("skills: {family} {conformant}/{total} conform");
    COMPARISONS.with(|comparisons| comparisons.borrow_mut().extend(report.comparisons));
    total
}

std::thread_local! {
    static COMPARISONS: std::cell::RefCell<Vec<Comparison>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

type CatalogAnswer = (
    Vec<(String, String)>,
    Vec<(
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        bool,
        Option<String>,
    )>,
    Vec<(String, String)>,
    usize,
);

pub(super) fn vocabulary<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .unwrap_or_default()
}

fn expected_catalog(scenario: &DiscoveryScenario) -> CatalogAnswer {
    let search_paths = scenario
        .search_paths
        .iter()
        .filter_map(|pair| Some((pair.first()?.clone(), pair.get(1)?.clone())))
        .collect();
    let published = scenario
        .published
        .iter()
        .map(|skill| {
            (
                skill.name.clone(),
                skill.source.clone(),
                skill.scope.clone(),
                skill.root.clone(),
                skill.rel_path.clone(),
                skill.user_invocable,
                skill.description.clone(),
            )
        })
        .collect();
    let issues = scenario
        .issues
        .iter()
        .map(|issue| (issue.root.clone(), issue.rel_path.clone()))
        .collect();
    (
        search_paths,
        published,
        issues,
        scenario.custom_skills_count,
    )
}

pub(super) fn substitute(entry: &str, roots: &BTreeMap<String, PathBuf>) -> String {
    let mut rendered = entry.to_owned();
    for (label, root) in roots {
        rendered = rendered.replace(
            &format!("${{{label}}}"),
            &root.to_string_lossy().replace('\\', "/"),
        );
    }
    rendered
}

pub(super) fn label_path(
    path: &Path,
    roots: &BTreeMap<String, PathBuf>,
) -> Option<(String, String)> {
    for (label, root) in roots {
        if let Ok(relative) = path.strip_prefix(root) {
            let relative = relative.to_string_lossy().replace('\\', "/");
            let relative = if relative.is_empty() {
                ".".to_owned()
            } else {
                relative
            };
            return Some((label.clone(), relative));
        }
    }
    None
}

fn discovery_answer(scenario: &DiscoveryScenario) -> Option<CatalogAnswer> {
    let scratch = tempfile::tempdir().expect("a scratch directory is available");
    let scratch_root =
        crate::platform::canonicalize(scratch.path()).expect("the scratch directory resolves");
    let mut roots: BTreeMap<String, PathBuf> = BTreeMap::new();
    for label in ["home", "project", "configured", "configured2"] {
        let root = scratch_root.join(label);
        fs::create_dir_all(&root).expect("the scenario root is writable");
        roots.insert(label.to_owned(), root);
    }
    for (label, files) in &scenario.tree {
        for (relative, content) in files {
            let target = roots[label].join(relative);
            fs::create_dir_all(target.parent().expect("scenario files sit under a root"))
                .expect("the scenario tree is writable");
            fs::write(&target, content).expect("the scenario file is writable");
        }
    }
    for symlink in &scenario.symlinks {
        let link = scratch_root.join(&symlink.link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&roots[&symlink.target], &link)
            .expect("the scenario symlink is creatable");
        #[cfg(not(unix))]
        {
            if std::os::windows::fs::symlink_dir(&roots[&symlink.target], &link).is_err() {
                eprintln!(
                    "skills: skipping discovery scenario `{}`: this platform cannot create \
                     the symlink it needs",
                    scenario.case
                );
                return None;
            }
        }
    }

    let cwd = roots[scenario.cwd.as_deref().unwrap_or("project")].clone();
    let projects = if scenario.project_trusted {
        vec![cwd.clone()]
    } else {
        Vec::new()
    };
    let configured = scenario
        .skill_paths
        .iter()
        .map(|entry| substitute(entry, &roots))
        .collect::<Vec<_>>();
    let walked = search_paths(&SearchInputs {
        configured: &configured,
        projects: &projects,
        vibe_home: &roots["home"].join(".vibe"),
        user_home: Some(&roots["home"]),
        working_directory: &cwd,
    });
    let observed_paths = walked
        .iter()
        .filter_map(|(path, _)| label_path(path, &roots))
        .collect::<Vec<_>>();
    let catalog = discover_extensions(
        &DiscoveryRoots {
            skills: SkillDiscovery {
                roots: walked,
                enabled: scenario.enabled_skills.clone(),
                disabled: scenario.disabled_skills.clone(),
                registry: None,
            },
            ..DiscoveryRoots::default()
        },
        BTreeMap::new(),
        builtin_skills(),
        BTreeMap::new(),
    );

    let mut published: Vec<_> = catalog
        .skills
        .values()
        .map(|skill| {
            let location = skill
                .path
                .as_ref()
                .and_then(|path| label_path(path, &roots));
            let unrecorded = scenario.published.iter().any(|entry| {
                entry.name == skill.name && entry.source == "local" && entry.root.is_none()
            });
            let (root, relative) = if unrecorded {
                (None, None)
            } else {
                location.map_or((None, None), |(root, relative)| {
                    (Some(root), Some(relative))
                })
            };
            let description = if skill.source == SkillSource::Builtin {
                None
            } else {
                Some(skill.description.clone())
            };
            (
                skill.name.clone(),
                vocabulary(skill.source),
                vocabulary(skill.scope),
                root,
                relative,
                skill.user_invocable,
                description,
            )
        })
        .collect();
    published.sort();
    let mut issues: Vec<_> = catalog
        .issues
        .iter()
        .filter(|issue| issue.mechanism == "skills")
        .filter_map(|issue| label_path(&issue.path, &roots))
        .collect();
    issues.sort();
    Some((
        observed_paths,
        published,
        issues,
        custom_skills_count(&catalog.skills),
    ))
}

fn custom_skills_count(skills: &BTreeMap<String, SkillDefinition>) -> usize {
    skills
        .values()
        .filter(|skill| skill.source != SkillSource::Builtin)
        .count()
}

fn digest_of(value: &str) -> Digested {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    Digested {
        prose: value.chars().count(),
        sha256: hex_encode(&hasher.finalize()),
    }
}

const fn error_label(kind: SkillParseErrorKind) -> &'static str {
    match kind {
        SkillParseErrorKind::Boundary => "boundary",
        SkillParseErrorKind::Yaml => "yaml",
        SkillParseErrorKind::Mapping => "mapping",
    }
}

fn metadata_fields(metadata: &SkillMetadata) -> Value {
    json!({
        "allowed_tools": metadata.allowed_tools,
        "compatibility": metadata.compatibility,
        "description": metadata.description,
        "license": metadata.license,
        "metadata": metadata.metadata,
        "name": metadata.name,
        "user_invocable": metadata.user_invocable,
        "disable_model_invocation": metadata.disable_model_invocation,
    })
}

fn named_definition(name: &str) -> SkillDefinition {
    SkillDefinition {
        name: name.to_owned(),
        description: String::new(),
        license: None,
        compatibility: None,
        metadata: BTreeMap::new(),
        allowed_tools: Vec::new(),
        user_invocable: true,
        model_invocable: true,
        body: String::new(),
        source: SkillSource::Local,
        scope: SkillScope::Global,
        path: None,
        registry: None,
    }
}

fn projection_definition(skill: &Value) -> SkillDefinition {
    let text = |field: &str| {
        skill
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let optional = |field: &str| {
        skill
            .get(field)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    SkillDefinition {
        name: text("name"),
        description: text("description"),
        license: optional("license"),
        compatibility: optional("compatibility"),
        metadata: skill
            .get("metadata")
            .and_then(Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|(key, value)| {
                        value.as_str().map(|value| (key.clone(), value.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        allowed_tools: skill
            .get("allowed_tools")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        user_invocable: skill
            .get("user_invocable")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        model_invocable: skill
            .get("model_invocable")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        body: text("prompt"),
        source: match skill.get("source").and_then(Value::as_str) {
            Some("builtin") => SkillSource::Builtin,
            Some("registry") => SkillSource::Registry,
            Some("plugin") => SkillSource::Plugin,
            _ => SkillSource::Local,
        },
        scope: match skill.get("scope").and_then(Value::as_str) {
            Some("project") => SkillScope::Project,
            Some("builtin") => SkillScope::Builtin,
            _ => SkillScope::Global,
        },
        path: None,
        registry: skill
            .get("registry")
            .map(|registry| crate::skills::RegistryRef {
                skill_id: registry["skill_id"].as_str().unwrap_or_default().to_owned(),
                version: registry["version"].as_i64().unwrap_or_default(),
                alias: registry
                    .get("alias")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            }),
    }
}

pub(super) fn store_item(spec: &Value) -> RegistrySkillItem {
    let text = |key: &str, default: &str| {
        spec.get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_owned()
    };
    let mut assets = serde_json::Map::new();
    for asset in spec
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let path = asset
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut content = serde_json::Map::new();
        if let Some(body) = asset.get("text").and_then(Value::as_str) {
            content.insert("textContent".to_owned(), json!(body));
        } else if let Some(raw) = asset.get("base64").and_then(Value::as_str) {
            content.insert("rawContent".to_owned(), json!(raw));
        }
        content.insert(
            "isExecutable".to_owned(),
            json!(
                asset
                    .get("executable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            ),
        );
        assets.insert(path.to_owned(), Value::Object(content));
    }
    let mut payload = json!({
        "skillId": text("skillId", "id-1"),
        "version": spec.get("version").and_then(Value::as_i64).unwrap_or(1),
        "skill": {
            "skillName": text("skillName", ""),
            "skillDescription": text("description", ""),
            "skillBody": text("body", "Registry body."),
            "skillAssets": assets,
        },
    });
    if let Some(name) = spec.get("metadataName").and_then(Value::as_str) {
        payload["metadata"] = json!({"name": name});
    }
    serde_json::from_value(payload).expect("the store item record parses")
}

pub(super) fn tree_of(root: &Path, mask: Option<(&str, &str)>) -> Value {
    let mut files = Vec::new();
    collect_files(root, root, &mut files);
    files.sort_by(|a, b| a.0.split('/').cmp(b.0.split('/')));
    Value::Array(
        files
            .into_iter()
            .map(|(path, content, exec)| {
                let content = match mask {
                    Some((needle, marker)) => content.replace(needle, marker),
                    None => content,
                };
                json!({
                    "path": path,
                    "content": content,
                    "exec": {"user": exec.0, "group": exec.1, "other": exec.2},
                })
            })
            .collect(),
    )
}

pub(super) fn collect_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<(String, String, (bool, bool, bool))>,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, files);
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .expect("collected files sit under their root")
            .to_string_lossy()
            .replace('\\', "/");
        let content = fs::read_to_string(&path).expect("the collected file is readable text");
        files.push((relative, content, exec_bits(&path)));
    }
}

#[cfg(unix)]
fn exec_bits(path: &Path) -> (bool, bool, bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = fs::metadata(path)
        .expect("the collected file has metadata")
        .permissions()
        .mode();
    (mode & 0o100 != 0, mode & 0o010 != 0, mode & 0o001 != 0)
}

#[cfg(not(unix))]
fn exec_bits(_path: &Path) -> (bool, bool, bool) {
    (false, false, false)
}

pub(super) fn comparable_tree_fields(answer: &Value) -> Value {
    if cfg!(unix) {
        return answer.clone();
    }
    let mut answer = answer.clone();
    strip_exec(&mut answer);
    answer
}

fn strip_exec(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.remove("exec");
            for nested in fields.values_mut() {
                strip_exec(nested);
            }
        }
        Value::Array(items) => {
            for nested in items {
                strip_exec(nested);
            }
        }
        _ => {}
    }
}

fn store_answer(case: &StoreCase, fallback: &mut Option<String>) -> Value {
    use crate::skills::registry::store;

    let scratch = tempfile::tempdir().expect("a scratch store is available");
    let root = crate::platform::canonicalize(scratch.path())
        .expect("the scratch store resolves")
        .join("store");
    fs::create_dir_all(&root).expect("the store root is writable");
    for prior in case.prior.iter().flatten() {
        let item = store_item(prior.get("item").expect("a prior record carries an item"));
        let name = prior
            .get("name")
            .and_then(Value::as_str)
            .expect("a prior record carries a name");
        store::materialize(&root, &item, name).expect("the prior materialization succeeds");
    }

    match case.op.as_str() {
        "skillDir" => {
            let id = case.id.as_deref().unwrap_or_default();
            let version = case.version.unwrap_or_default();
            match store::skill_dir(&root, id, version) {
                Err(store::StoreError::UnsafeId(_)) => json!({"error": "unsafeId"}),
                Err(error) => json!({"error": error.to_string()}),
                Ok(path) => {
                    let resolved =
                        crate::platform::canonicalize(&root).unwrap_or_else(|_| root.clone());
                    json!({
                        "relPath": path
                            .strip_prefix(&resolved)
                            .expect("a safe id resolves under the store root")
                            .to_string_lossy()
                            .replace('\\', "/"),
                    })
                }
            }
        }
        "materialize" => {
            let item = store_item(
                case.item
                    .as_ref()
                    .expect("a materialize case carries an item"),
            );
            let name = case.name.as_deref().unwrap_or_default();
            let result = if case.fail_write == Some(true) {
                store::materialize_with(&root, &item, name, &|_, _| {
                    Err(std::io::Error::other("scripted write failure"))
                })
            } else {
                store::materialize(&root, &item, name)
            };
            let outcome = match &result {
                Err(_) => "raised",
                Ok(Some(_)) => "stored",
                Ok(None) => "skipped",
            };
            let version_dir = store::skill_dir(&root, &item.skill_id, item.version)
                .expect("the recorded ids are safe");
            let mask = (case.case == "materialize-fallback-description").then(|| {
                let sentence = store::fallback_description(name);
                *fallback = Some(sentence.clone());
                sentence
            });
            let tree = if version_dir.is_dir() {
                tree_of(
                    &version_dir,
                    mask.as_deref()
                        .map(|needle| (needle, "{fallbackDescription}")),
                )
            } else {
                Value::Null
            };
            let parent = version_dir
                .parent()
                .expect("a version directory has a parent");
            let mut leftovers: Vec<String> = if parent.is_dir() {
                fs::read_dir(parent)
                    .expect("the id directory is readable")
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|entry| {
                        Some(entry.as_str())
                            != version_dir.file_name().and_then(|name| name.to_str())
                    })
                    .collect()
            } else {
                Vec::new()
            };
            leftovers.sort();
            json!({"outcome": outcome, "tree": tree, "leftoverEntries": leftovers})
        }
        "latestMaterialized" => {
            let id = case.id.as_deref().unwrap_or_default();
            json!({
                "latest": store::latest_materialized(&root, id).expect("the recorded ids are safe"),
            })
        }
        "exportLocal" => {
            let target = scratch.path().join("exported");
            store::export_local(
                &root,
                case.id.as_deref().unwrap_or_default(),
                case.version.unwrap_or_default(),
                &target,
            )
            .expect("the recorded export succeeds");
            json!({"tree": tree_of(&target, None)})
        }
        "prune" => {
            let active: BTreeSet<(String, i64)> = case
                .active
                .clone()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let claimed: Option<BTreeSet<(String, i64)>> = case
                .recheck
                .clone()
                .map(|claimed| claimed.into_iter().collect());
            let recheck = || claimed.clone().unwrap_or_default();
            store::prune(
                &root,
                &active,
                claimed
                    .is_some()
                    .then_some(&recheck as &dyn Fn() -> BTreeSet<(String, i64)>),
            )
            .expect("the recorded prune succeeds");
            let mut surviving = Vec::new();
            collect_files(&root, &root, &mut surviving);
            let mut surviving: Vec<String> =
                surviving.into_iter().map(|(path, _, _)| path).collect();
            surviving.sort_by(|a, b| a.split('/').cmp(b.split('/')));
            json!({"surviving": surviving})
        }
        other => json!({"error": format!("the port has no comparator for op {other:?}")}),
    }
}

fn store_expected(case: &StoreCase) -> Value {
    match case.op.as_str() {
        "skillDir" => match &case.error {
            Some(error) => json!({"error": error}),
            None => json!({"relPath": case.rel_path}),
        },
        "materialize" => json!({
            "outcome": case.outcome,
            "tree": case.tree.clone().unwrap_or(Value::Null),
            "leftoverEntries": case.leftover_entries.clone().unwrap_or_default(),
        }),
        "latestMaterialized" => json!({"latest": case.latest}),
        "exportLocal" => json!({"tree": case.tree.clone().unwrap_or(Value::Null)}),
        "prune" => json!({"surviving": case.surviving.clone().unwrap_or_default()}),
        other => json!({"error": format!("the corpus has no comparator for op {other:?}")}),
    }
}

pub(super) fn manifest_entries(manifest: &SkillManifest) -> Value {
    Value::Array(
        manifest
            .skills
            .iter()
            .map(|entry| {
                json!({
                    "name": entry.name,
                    "skill_id": entry.skill_id,
                    "version": match &entry.version {
                        ManifestVersion::Frozen(version) => json!(version),
                        ManifestVersion::Alias(alias) => json!(alias),
                    },
                    "description": entry.description,
                })
            })
            .collect(),
    )
}

fn manifest_entry(name: &str, skill_id: &str, version: ManifestVersion) -> ManifestEntry {
    ManifestEntry {
        name: name.to_owned(),
        skill_id: skill_id.to_owned(),
        version,
        description: String::new(),
    }
}

fn manifest_answer(case: &ManifestCase) -> (Value, Value) {
    use crate::skills::registry::manifest;

    let scratch = tempfile::tempdir().expect("a scratch manifest directory is available");
    let workdir = crate::platform::canonicalize(scratch.path())
        .expect("the scratch manifest directory resolves");
    match case.case.as_str() {
        "alias-for-string-version" => {
            let entry = manifest_entry("a", "x", ManifestVersion::Alias("latest".to_owned()));
            let applied = match ManifestVersion::default() {
                ManifestVersion::Frozen(version) => json!(version),
                ManifestVersion::Alias(alias) => json!(alias),
            };
            (
                json!({
                    "version": case.version,
                    "alias": case.alias,
                    "defaultVersionApplied": case.default_version_applied,
                }),
                json!({
                    "version": "latest",
                    "alias": entry.alias(),
                    "defaultVersionApplied": applied,
                }),
            )
        }
        "alias-for-integer-version" => {
            let entry = manifest_entry("a", "x", ManifestVersion::Frozen(3));
            (
                json!({"version": case.version, "alias": case.alias}),
                json!({"version": 3, "alias": entry.alias()}),
            )
        }
        "upsert-replaces-by-name" => {
            let mut manifest = SkillManifest::default();
            manifest.upsert(manifest_entry("a", "x", ManifestVersion::Frozen(1)));
            manifest.upsert(manifest_entry("a", "x", ManifestVersion::Frozen(2)));
            manifest.upsert(manifest_entry(
                "b",
                "y",
                ManifestVersion::Alias("latest".to_owned()),
            ));
            (
                json!({"skills": case.skills}),
                json!({"skills": manifest_entries(&manifest)}),
            )
        }
        "upsert-replaces-by-skill-id" => {
            let mut manifest = SkillManifest::default();
            manifest.upsert(manifest_entry(
                "old-name",
                "same-id",
                ManifestVersion::Frozen(1),
            ));
            manifest.upsert(manifest_entry(
                "other",
                "other-id",
                ManifestVersion::Frozen(1),
            ));
            manifest.upsert(manifest_entry(
                "new-name",
                "same-id",
                ManifestVersion::Frozen(2),
            ));
            (
                json!({"skills": case.skills}),
                json!({"skills": manifest_entries(&manifest)}),
            )
        }
        "remove-by-name" => {
            let mut manifest = SkillManifest::default();
            manifest.upsert(manifest_entry("a", "x", ManifestVersion::Frozen(2)));
            manifest.upsert(manifest_entry(
                "b",
                "y",
                ManifestVersion::Alias("latest".to_owned()),
            ));
            let removed_existing = manifest.remove("a");
            let removed_missing = manifest.remove("missing");
            (
                json!({
                    "removedExisting": case.removed_existing,
                    "removedMissing": case.removed_missing,
                    "skills": case.skills,
                }),
                json!({
                    "removedExisting": removed_existing,
                    "removedMissing": removed_missing,
                    "skills": manifest_entries(&manifest),
                }),
            )
        }
        "save-toml-shape" | "save-load-roundtrip" => {
            let mut pinned = manifest_entry("grill-me", "uuid-1", ManifestVersion::Frozen(3));
            pinned.description = "pinned".to_owned();
            let fresh = manifest_entry(
                "fresh",
                "uuid-2",
                ManifestVersion::Alias("latest".to_owned()),
            );
            let to_save = SkillManifest {
                skills: vec![pinned, fresh],
            };
            let saved = workdir.join("skills.toml");
            manifest::save(&saved, &to_save).expect("the manifest saves");
            if case.case == "save-toml-shape" {
                (
                    json!({"skills": case.skills, "toml": case.toml}),
                    json!({
                        "skills": manifest_entries(&to_save),
                        "toml": fs::read_to_string(&saved).expect("the saved manifest reads"),
                    }),
                )
            } else {
                let loaded = manifest::load(&saved);
                (
                    json!({"lossless": case.lossless, "skills": case.skills}),
                    json!({
                        "lossless": loaded.manifest == to_save,
                        "skills": manifest_entries(&loaded.manifest),
                    }),
                )
            }
        }
        "save-creates-parents" => {
            let nested = workdir.join("nested").join("deeper").join("skills.toml");
            manifest::save(&nested, &SkillManifest::default()).expect("the manifest saves");
            (
                json!({"created": case.created}),
                json!({"created": nested.is_file()}),
            )
        }
        "load-missing-returns-empty" => (
            json!({"skills": case.skills}),
            json!({"skills": manifest_entries(&manifest::load(&workdir.join("absent.toml")).manifest)}),
        ),
        "load-malformed-returns-empty" => {
            let malformed = workdir.join("bad.toml");
            fs::write(&malformed, "this is = = not valid toml [[[").expect("the fixture writes");
            (
                json!({"skills": case.skills}),
                json!({"skills": manifest_entries(&manifest::load(&malformed).manifest)}),
            )
        }
        "load-invalid-entry-returns-empty" | "load-ignores-unknown-keys" => {
            let document = workdir.join("document.toml");
            fs::write(
                &document,
                case.toml.as_deref().expect("the case records its document"),
            )
            .expect("the fixture writes");
            let loaded = manifest::load(&document);
            if case.case == "load-invalid-entry-returns-empty" {
                assert!(
                    loaded.warning.is_some(),
                    "a well-formed document of the wrong shape carries a warning"
                );
            }
            (
                json!({"skills": case.skills}),
                json!({"skills": manifest_entries(&loaded.manifest)}),
            )
        }
        "global-manifest-under-vibe-home" => {
            let home = workdir.join("home");
            fs::create_dir_all(&home).expect("the scenario home is writable");
            let global = manifest::global_manifest_path(&home.join(".vibe"));
            (
                json!({"relPath": case.rel_path}),
                json!({
                    "relPath": global
                        .strip_prefix(&home)
                        .expect("the global manifest sits under the home")
                        .to_string_lossy()
                        .replace('\\', "/"),
                }),
            )
        }
        "project-paths-dedup-and-drop-global" => {
            let home = workdir.join("home");
            fs::create_dir_all(&home).expect("the scenario home is writable");
            let home = crate::platform::canonicalize(&home).expect("the scenario home resolves");
            let project_a = workdir.join("proj-a");
            let project_b = workdir.join("proj-b");
            let roots = vec![
                home.clone(),
                project_a.clone(),
                project_b.clone(),
                project_a.clone(),
            ];
            let labeled = [
                (home.clone(), "home"),
                (project_a, "projectA"),
                (project_b, "projectB"),
            ];
            let observed: Vec<Value> =
                manifest::project_manifest_paths(&home.join(".vibe"), &roots)
                    .into_iter()
                    .map(|path| {
                        let (relative, label) = labeled
                            .iter()
                            .find_map(|(root, label)| {
                                let resolved = crate::platform::canonicalize(root)
                                    .unwrap_or_else(|_| root.clone());
                                path.strip_prefix(&resolved)
                                    .ok()
                                    .map(|relative| (relative.to_path_buf(), label))
                            })
                            .expect("a collected path sits under a scenario root");
                        json!({
                            "root": label,
                            "relPath": relative.to_string_lossy().replace('\\', "/"),
                        })
                    })
                    .collect();
            (json!({"paths": case.paths}), json!({"paths": observed}))
        }
        other => (
            json!({"case": other}),
            json!({"error": "the port has no comparator for this case"}),
        ),
    }
}

#[test]
fn the_committed_corpus_replays_every_family_the_reference_answered() {
    let text = fs::read_to_string(repo_root().join(CORPUS_RELATIVE))
        .expect("the skills corpus is readable");
    let corpus = corpus();
    COMPARISONS.with(|comparisons| comparisons.borrow_mut().clear());
    let mut scenarios = 0;

    let mut report = Report::default();
    for case in &corpus.frontmatter {
        let expected = (
            case.error.clone(),
            case.frontmatter.clone(),
            case.body.clone(),
        );
        let observed = match parse_skill_markdown(&case.content) {
            Ok((frontmatter, body)) => (None, Some(Value::Object(frontmatter)), Some(body)),
            Err(error) => (Some(error_label(error.kind).to_owned()), None, None),
        };
        report.check("frontmatter", &case.case, "parse", &expected, &observed);
    }
    scenarios += settle(report, "frontmatter");

    let mut report = Report::default();
    for case in &corpus.metadata {
        let mapping = case
            .frontmatter
            .as_object()
            .unwrap_or_else(|| panic!("`{}` holds a frontmatter mapping", case.case));
        let observed = match SkillMetadata::validate(mapping) {
            Ok(metadata) => (true, Some(metadata_fields(&metadata))),
            Err(_) => (false, None),
        };
        report.check(
            "metadata",
            &case.case,
            "verdict",
            &(case.accepted, case.fields.clone()),
            &observed,
        );
    }
    scenarios += settle(report, "metadata");

    let mut report = Report::default();
    for scenario in &corpus.discovery {
        let Some(observed) = discovery_answer(scenario) else {
            continue;
        };
        report.check(
            "discovery",
            &scenario.case,
            "catalog",
            &expected_catalog(scenario),
            &observed,
        );
    }
    scenarios += settle(report, "discovery");

    let mut report = Report::default();
    for case in &corpus.filtering {
        let mut skills = builtin_skills();
        skills.extend(
            case.skills
                .iter()
                .map(|name| (name.clone(), named_definition(name))),
        );
        apply_filters(
            &mut skills,
            &SkillDiscovery {
                roots: Vec::new(),
                enabled: case.enabled_skills.clone(),
                disabled: case.disabled_skills.clone(),
                registry: None,
            },
        );
        let mut kept = case.kept.clone();
        kept.sort();
        report.check(
            "filtering",
            &case.case,
            "kept",
            &kept,
            &skills.keys().cloned().collect::<Vec<_>>(),
        );
        report.check(
            "filtering",
            &case.case,
            "customSkillsCount",
            &case.custom_skills_count,
            &custom_skills_count(&skills),
        );
    }
    scenarios += settle(report, "filtering");

    let mut report = Report::default();
    for case in &corpus.projection {
        report.check(
            "projection",
            &case.case,
            "summary",
            &case.summary,
            &skill_summary(&projection_definition(&case.skill)),
        );
    }
    scenarios += settle(report, "projection");

    let mut report = Report::default();
    let mut fallback = None;
    for case in &corpus.store.cases {
        let observed = store_answer(case, &mut fallback);
        report.check(
            "store",
            &case.case,
            "answer",
            &comparable_tree_fields(&store_expected(case)),
            &comparable_tree_fields(&observed),
        );
    }
    let fallback = fallback.expect("the fallback-description case ran");
    report.check(
        "store",
        "fallbackDescription",
        "digest",
        &corpus.store.fallback_description,
        &digest_of(&fallback),
    );
    scenarios += settle(report, "store");

    let mut report = Report::default();
    for case in &corpus.manifest {
        let (expected, observed) = manifest_answer(case);
        report.check("manifest", &case.case, "answer", &expected, &observed);
    }
    scenarios += settle(report, "manifest");

    scenarios += super::skills_registry_parity_tests::replay(
        &corpus.loading,
        &corpus.installed_marks,
        &corpus.lifecycle,
        &corpus.sync,
        &corpus.service,
        &corpus.ledger,
    );

    let mut report = Report::default();
    let seeded = builtin_skills();
    report.check(
        "builtins",
        "count",
        "count",
        &corpus.builtins.count,
        &seeded.len(),
    );
    for expected in &corpus.builtins.skills {
        let Some(skill) = seeded.get(&expected.name) else {
            report.check("builtins", &expected.name, "present", &true, &false);
            continue;
        };
        report.check(
            "builtins",
            &expected.name,
            "userInvocable",
            &expected.user_invocable,
            &skill.user_invocable,
        );
        report.check(
            "builtins",
            &expected.name,
            "hasPath",
            &expected.has_path,
            &skill.path.is_some(),
        );
        report.check(
            "builtins",
            &expected.name,
            "source",
            &expected.source,
            &vocabulary(skill.source),
        );
        report.check(
            "builtins",
            &expected.name,
            "scope",
            &expected.scope,
            &vocabulary(skill.scope),
        );
        report.check(
            "builtins",
            &format!("builtinProse-{}", expected.name),
            "prompt digest",
            &expected.prompt,
            &digest_of(&skill.body),
        );
        report.check(
            "builtins",
            &format!("builtinProse-{}-description", expected.name),
            "description digest",
            &expected.description,
            &digest_of(&skill.description),
        );
    }
    scenarios += settle(report, "builtins");

    println!(
        "skills: {scenarios} scenarios across 13 families plus the builtin catalog replayed at {}",
        &corpus.reference.commit[..12],
    );
    assert!(
        scenarios >= MINIMUM_SCENARIOS,
        "the corpus replays {scenarios} scenarios, below the {MINIMUM_SCENARIOS} this test \
         commits to; regenerate it with {CAPTURE_SCRIPT}"
    );

    let mut tally = Tally::new(&text, entries(LEDGER));
    tally.differ(nested_differences(1));
    for comparison in COMPARISONS.with(std::cell::RefCell::take) {
        let reference = json!({ comparison.field.as_str(): comparison.expected });
        let port = json!({ comparison.field.as_str(): comparison.actual });
        let found = nested_differences(1)(&reference, &port);
        assert_eq!(
            found.is_empty(),
            comparison.equal,
            "{}",
            comparison.scenario
        );
        tally.record(&comparison.scenario, &reference, &port, found);
    }
    tally.conclude("skills parity:");
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    let Some(root) = pinned_reference("skills") else {
        return;
    };
    let run = crate::parity::replay::RunDirectory::new("skills");
    let recaptured = run.join("skills-corpus.json");
    let capture = Capture {
        script: CAPTURE_SCRIPT,
        family: &[],
        arguments: &[],
    };
    capture.recapture(
        &root,
        &["--output".as_ref(), recaptured.as_os_str()],
        &recaptured,
        &repo_root().join(CORPUS_RELATIVE),
    );
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(CORPUS_RELATIVE, DEBT_NOTES);
}
