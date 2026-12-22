use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use serde_json::{Map, Value};
use vibe_core::experiments::{EVAL_CACHE_FILE_NAME, hash_api_key};
use vibe_core::identity::{IdentityFuture, IdentityResolver, IdentityResult};
use vibe_core::parity::debt::{Debt, Note, assert_notes};
use vibe_core::parity::{REFERENCE_COMMIT, is_pin_commit};
use vibe_core::telemetry::ExperimentExposures;
use vibe_core::whoami::{WhoAmIResolver, WhoAmIResult};

use super::SessionExperiments;
use super::tests::{EvalStub, credentials, service};

const CORPUS_RELATIVE: &str = "crates/vibe-app-server/tests/experiments/corpus.json";
const HEADING: &str = "experiments startup parity:";
const CAPTURE_SCRIPT: &str = "scripts/parity/experiments.py";
const CORPUS_SCHEMA_VERSION: u64 = 2;
const METADATA: [&str; 3] = ["schemaVersion", "reference", "note"];
const ORACLE_KEY: &str = "oracle-mistral-sentinel";
const INPUTS: [&str; 3] = ["document", "cached", "live"];
const ANSWERS: [&str; 5] = [
    "startConfig",
    "awaitingExperimentModel",
    "afterLookup",
    "awaitingAfterLookup",
    "cachedAfterLookup",
];
const FIELDS: [&str; 4] = [
    "system_prompt_id",
    "managed_shell_tools_enabled",
    "smart_approve_available",
    "experimental_enable_registry_skills",
];
const MINIMUM_COMPARISONS: usize = 75;

const DIVERGENCES: &[(&str, &str)] = &[];

const DEBT_NOTES: &[Note] = &[
    Note {
        scenarios: &["*"],
        pointers: &["/awaitingExperimentModel"],
        reason: "since v3.0.0 the reference delays a session's opening turn on the eval \
                 under four conditions together: evaluation is enabled at all (telemetry on, \
                 opted into A/B testing, a Mistral key present), the configuration pins no \
                 model, this process has seen no eval failure, and the session started \
                 without a cached eval \
                 (experiments_wait_needed in vibe/core/experiments/wait.py); every gate \
                 document pins `oracle`, so the reference never waits, while this port still \
                 waits whenever no cached eval loaded",
    },
    Note {
        scenarios: &["mistral-active/cached"],
        pointers: &["/afterLookup"],
        reason: LIVE_VARIANTS_APPLY,
    },
    Note {
        scenarios: &["mistral-active/cached-at-the-baseline"],
        pointers: &["/afterLookup"],
        reason: LIVE_VARIANTS_APPLY,
    },
];

const LIVE_VARIANTS_APPLY: &str = "v3.0.0 applies the live eval's variants to the open \
                                   session's configuration once the lookup lands \
                                   (_apply_experiment_variants in \
                                   vibe/app_server/_unified_harness_backend_adapter.py), even \
                                   when the session opened on a cached eval; this port keeps \
                                   the configuration the cached eval produced until the next \
                                   session";

fn repo_root() -> PathBuf {
    vibe_core::platform::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("the workspace root resolves")
}

fn corpus() -> Map<String, Value> {
    let text = fs::read_to_string(repo_root().join(CORPUS_RELATIVE)).expect("the corpus reads");
    let corpus = serde_json::from_str::<Value>(&text)
        .expect("the corpus parses")
        .as_object()
        .cloned()
        .expect("the corpus is an object");
    assert_eq!(
        corpus.get("schemaVersion").and_then(Value::as_u64),
        Some(CORPUS_SCHEMA_VERSION)
    );
    assert!(
        corpus
            .get("reference")
            .and_then(|reference| reference.get("commit"))
            .and_then(Value::as_str)
            .is_some_and(is_pin_commit),
        "the corpus was captured at another pin; regenerate it with {CAPTURE_SCRIPT}"
    );
    corpus
}

struct OracleUser;

impl IdentityResolver for OracleUser {
    fn resolve<'a>(
        &'a self,
        _base_url: &'a str,
        _api_key: &'a str,
        _timeout: Option<std::time::Duration>,
    ) -> IdentityFuture<'a, Option<IdentityResult>> {
        Box::pin(std::future::ready(Some(IdentityResult {
            id: "oracle-user".to_owned(),
            email: None,
            first_name: None,
            last_name: None,
            workspace: None,
            organization: None,
        })))
    }
}

struct NoAccount;

impl WhoAmIResolver for NoAccount {
    fn resolve<'a>(
        &'a self,
        _base_url: &'a str,
        _api_key: &'a str,
        _timeout: Option<std::time::Duration>,
    ) -> IdentityFuture<'a, Option<WhoAmIResult>> {
        Box::pin(std::future::ready(None))
    }
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn read_configuration(service: &crate::workspace::WorkspaceService) -> (Value, bool) {
    let snapshot = service
        .layered_config()
        .load()
        .expect("the configuration composes");
    let fields = FIELDS
        .into_iter()
        .map(|field| {
            let value = snapshot
                .effective
                .get(field)
                .and_then(|value| serde_json::to_value(value).ok())
                .unwrap_or(Value::Null);
            (field.to_owned(), value)
        })
        .collect::<Map<_, _>>();
    (Value::Object(fields), snapshot.awaiting_experiment_model)
}

fn cached_payload(vibe_home: &std::path::Path) -> Value {
    fs::read_to_string(vibe_home.join(EVAL_CACHE_FILE_NAME))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|entries| {
            entries
                .get(hash_api_key(ORACLE_KEY))?
                .get("payload")
                .cloned()
        })
        .unwrap_or(Value::Null)
}

async fn port_case(case: &Map<String, Value>) -> Map<String, Value> {
    let live = case.get("live").map(Value::to_string).unwrap_or_default();
    let stub = EvalStub::start(live).await;
    let document = case
        .get("document")
        .and_then(Value::as_str)
        .expect("every startup case carries its document")
        .replacen(
            "[experiments]\n",
            &format!(
                "[experiments]\napi_host = \"http://127.0.0.1:{}\"\nclient_key = \"sdk-oracle\"\n",
                stub.port
            ),
            1,
        );
    let root = tempfile::tempdir().expect("a scratch directory");
    let vibe_home = root.path().join("home/.vibe");
    fs::create_dir_all(&vibe_home).expect("the vibe home");
    if let Some(seed) = case.get("cached").and_then(Value::as_object) {
        let owner = match seed.get("owner").and_then(Value::as_str) {
            Some("oracle") => hash_api_key(ORACLE_KEY),
            _ => "0".repeat(32),
        };
        let age = seed
            .get("ageSeconds")
            .and_then(Value::as_i64)
            .expect("a seed records its age");
        let entries = serde_json::json!({
            owner: {
                "stored_at_timestamp": now_seconds() - age,
                "payload": seed.get("payload").cloned().unwrap_or(Value::Null),
            }
        });
        fs::write(vibe_home.join(EVAL_CACHE_FILE_NAME), entries.to_string())
            .expect("the seed writes");
    }
    let service = service(root.path(), &document);
    let working = service
        .layered_config()
        .working_directory()
        .display()
        .to_string();
    let session_id = service
        .session_store()
        .create("oracle-new-session", &working, None, 1)
        .expect("the session is named")
        .id;

    let experiments = Arc::new(
        SessionExperiments::new(
            &service,
            credentials(),
            None,
            ExperimentExposures::default(),
        )
        .resolving_identity_through(Arc::new(OracleUser))
        .resolving_account_through(Arc::new(NoAccount)),
    );
    let mut answers = Map::new();
    let (start_config, _) = read_configuration(&service);
    answers.insert("startConfig".to_owned(), start_config);
    experiments.start(&session_id);
    let (_, awaiting) = read_configuration(&service);
    assert_eq!(
        awaiting,
        experiments.awaiting_model(),
        "the configuration publishes what the enrollment decided"
    );
    answers.insert("awaitingExperimentModel".to_owned(), Value::Bool(awaiting));
    experiments.settle().await;
    let (after, awaiting_after) = read_configuration(&service);
    assert_eq!(awaiting_after, experiments.awaiting_model());
    answers.insert("afterLookup".to_owned(), after);
    answers.insert(
        "awaitingAfterLookup".to_owned(),
        Value::Bool(awaiting_after),
    );
    answers.insert("cachedAfterLookup".to_owned(), cached_payload(&vibe_home));
    experiments.close().await;
    answers
}

#[tokio::test]
async fn the_committed_corpus_replays_against_this_port() {
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/experiments/corpus.json",
    );
    let corpus = corpus();
    let families = corpus
        .keys()
        .map(String::as_str)
        .filter(|key| !METADATA.contains(key))
        .collect::<Vec<_>>();
    assert_eq!(
        families,
        ["startup"],
        "the corpus and this replay disagree on which families exist"
    );
    let cases = corpus
        .get("startup")
        .and_then(Value::as_array)
        .expect("the startup family is a list");
    let mut comparisons = 0;
    let mut divergences = Vec::new();
    let mut observed = Vec::new();
    let mut debt = Debt::load(CORPUS_RELATIVE, HEADING);
    for case in cases {
        let case = case.as_object().expect("a case is an object");
        let identifier = case.get("id").and_then(Value::as_str).unwrap_or_default();
        let unread = case
            .keys()
            .filter(|key| {
                *key != "id" && !INPUTS.contains(&key.as_str()) && !ANSWERS.contains(&key.as_str())
            })
            .collect::<Vec<_>>();
        assert!(
            unread.is_empty(),
            "the {identifier} case carries fields this replay does not read: {unread:?}"
        );
        let answers = port_case(case).await;
        for field in ANSWERS {
            let Some(expected) = case.get(field) else {
                continue;
            };
            comparisons += 1;
            let actual = answers.get(field).unwrap_or(&Value::Null);
            if actual != expected {
                let key = format!("startup/{field}/{identifier}");
                let pointer = format!("/{field}");
                if DIVERGENCES.iter().any(|(entry, _)| *entry == key) {
                    observed.push(key);
                } else if !debt.absorb(identifier, &pointer) {
                    divergences.push(format!("{key}: reference {expected}, port {actual}"));
                    observed.push(key);
                }
            }
        }
    }
    let gaps = debt.covered();
    println!(
        "experiments startup: {}/{comparisons} conform across {} cases ({} ledgered, {gaps} \
         gaps) at {}",
        comparisons - observed.len() - gaps,
        cases.len(),
        observed.len() - divergences.len(),
        &REFERENCE_COMMIT[..12],
    );
    assert!(
        divergences.is_empty(),
        "the startup family diverges from the reference where no ledger entry records it:\n{}",
        divergences.join("\n")
    );
    let stale = DIVERGENCES
        .iter()
        .map(|(entry, _)| *entry)
        .filter(|entry| !observed.iter().any(|key| key == entry))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these startup entries conform now and their ledger entry is stale: {stale:?}"
    );
    assert!(
        comparisons >= MINIMUM_COMPARISONS,
        "the corpus replays {comparisons} comparisons, below the {MINIMUM_COMPARISONS} floor; \
         regenerate it with {CAPTURE_SCRIPT}"
    );
    debt.assert_settled();
    vibe_core::parity::figures::assert_figures(
        HEADING,
        "crates/vibe-app-server/tests/experiments/corpus.json",
        vibe_core::parity::figures::Figures {
            conformant: comparisons - observed.len() - gaps,
            accepted: observed.len(),
            total: comparisons,
            accepted_differences: observed.len(),
            gap_differences: gaps,
            prose_differences: 0,
        },
        serde_json::json!({ "entries": DIVERGENCES.len() }),
    );
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    let Some(root) = vibe_core::parity::replay::pinned_reference("experiments startup") else {
        return;
    };
    let run = vibe_core::parity::replay::RunDirectory::new("experiments-startup");
    let repository = repo_root();
    let recaptured = run.join("startup-corpus.json");
    let output = Command::new("python3")
        .arg(repository.join(CAPTURE_SCRIPT))
        .args(["--reference".as_ref(), root.as_os_str()])
        .arg("--output")
        .arg(run.join("startup-full.json"))
        .arg("--corpus")
        .arg(run.join("startup-engine-corpus.json"))
        .arg("--startup-corpus")
        .arg(&recaptured)
        .current_dir(&repository)
        .output()
        .expect("the experiments capture script runs");
    assert!(
        output.status.success(),
        "the experiments capture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fresh: Value = serde_json::from_str(
        &fs::read_to_string(&recaptured).expect("the recaptured corpus is readable"),
    )
    .expect("the recaptured corpus parses");
    let committed: Value = serde_json::from_str(
        &fs::read_to_string(repository.join(CORPUS_RELATIVE)).expect("the corpus is readable"),
    )
    .expect("the corpus parses");
    assert_eq!(
        fresh, committed,
        "the pinned reference no longer answers what the committed corpus records; regenerate it \
         with `{CAPTURE_SCRIPT}`"
    );
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(CORPUS_RELATIVE, DEBT_NOTES);
}
