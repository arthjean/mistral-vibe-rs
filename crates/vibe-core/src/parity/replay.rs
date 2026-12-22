#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the replay is test machinery: an expectation that fails is the calling test failing"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

#[cfg(test)]
mod replay_tests;

#[must_use]
pub fn repository() -> PathBuf {
    crate::platform::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("the workspace root resolves")
}

#[must_use]
pub fn scenarios(corpus: &Value) -> BTreeMap<String, &Value> {
    corpus["scenarios"]
        .as_array()
        .expect("the corpus holds a scenario list")
        .iter()
        .map(|entry| {
            (
                entry["name"]
                    .as_str()
                    .expect("every scenario is named")
                    .to_owned(),
                entry,
            )
        })
        .collect()
}

#[must_use]
pub fn differences(reference: &Value, port: &Value) -> Vec<String> {
    let mut found = Vec::new();
    collect_differences(reference, port, "", &mut found);
    found
}

fn collect_differences(reference: &Value, port: &Value, pointer: &str, found: &mut Vec<String>) {
    if is_digest(reference) || is_digest(port) {
        if reference != port {
            found.push(pointer.to_owned());
        }
        return;
    }
    match (reference, port) {
        (Value::Object(left), Value::Object(right)) => {
            let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
            for key in keys {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => {
                        collect_differences(left, right, &child, found);
                    }
                    _ => found.push(child),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            for index in 0..left.len().max(right.len()) {
                let child = format!("{pointer}/{index}");
                match (left.get(index), right.get(index)) {
                    (Some(left), Some(right)) => {
                        collect_differences(left, right, &child, found);
                    }
                    _ => found.push(child),
                }
            }
        }
        _ if reference != port => found.push(pointer.to_owned()),
        _ => {}
    }
}

#[must_use]
pub fn nested(path: &[&str], value: Option<Value>) -> Value {
    path.iter()
        .rev()
        .fold(value, |inner, key| {
            let mut object = serde_json::Map::new();
            if let Some(inner) = inner {
                object.insert((*key).to_owned(), inner);
            }
            Some(Value::Object(object))
        })
        .unwrap_or(Value::Null)
}

pub fn nested_differences(depth: usize) -> impl Fn(&Value, &Value) -> Vec<String> + Copy {
    move |reference, port| {
        let mut found = Vec::new();
        collect_nested(reference, port, "", depth, &mut found);
        found
    }
}

fn collect_nested(
    reference: &Value,
    port: &Value,
    pointer: &str,
    depth: usize,
    found: &mut Vec<String>,
) {
    match (reference, port) {
        (Value::Object(left), Value::Object(right)) if depth > 0 => {
            let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
            for key in keys {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => {
                        collect_nested(left, right, &child, depth - 1, found);
                    }
                    _ => found.push(child),
                }
            }
        }
        _ if reference != port => found.push(pointer.to_owned()),
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValuedDifference {
    pub pointer: String,
    pub expected: Value,
    pub actual: Value,
}

#[must_use]
pub fn valued_differences(expected: &Value, actual: &Value) -> Vec<ValuedDifference> {
    let mut found = Vec::new();
    collect_valued(expected, actual, "", &mut found);
    found
}

fn collect_valued(
    expected: &Value,
    actual: &Value,
    pointer: &str,
    found: &mut Vec<ValuedDifference>,
) {
    let absent = || Value::String("absent".to_owned());
    match (expected, actual) {
        (Value::Object(left), Value::Object(right)) => {
            let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
            for key in keys {
                let child = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => collect_valued(left, right, &child, found),
                    (left, right) => found.push(ValuedDifference {
                        pointer: child,
                        expected: left.cloned().unwrap_or_else(absent),
                        actual: right.cloned().unwrap_or_else(absent),
                    }),
                }
            }
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                collect_valued(left, right, &format!("{pointer}/{index}"), found);
            }
        }
        _ if expected == actual => {}
        _ => found.push(ValuedDifference {
            pointer: pointer.to_owned(),
            expected: expected.clone(),
            actual: actual.clone(),
        }),
    }
}

#[must_use]
pub fn is_digest(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == 2 && object.contains_key("prose") && object.contains_key("sha256")
    })
}

#[must_use]
pub fn pointer_matches(pattern: &str, pointer: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    let pointer: Vec<&str> = pointer.split('/').collect();
    segments_match(&pattern, &pointer)
}

fn segments_match(pattern: &[&str], pointer: &[&str]) -> bool {
    match pattern.split_first() {
        None => pointer.is_empty(),
        Some((&"**", rest)) => {
            (1..=pointer.len()).any(|taken| segments_match(rest, &pointer[taken..]))
        }
        Some((expected, rest)) => pointer.split_first().is_some_and(|(segment, remaining)| {
            (*expected == "*" || expected == segment) && segments_match(rest, remaining)
        }),
    }
}

#[must_use]
pub fn pointer_within(prefix: &str, pointer: &str) -> bool {
    let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
    pointer
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[must_use]
pub fn pointer_ends_with(suffix: &str, pointer: &str) -> bool {
    let suffix = suffix.strip_suffix('/').unwrap_or(suffix);
    pointer
        .strip_suffix(suffix)
        .is_some_and(|rest| suffix.starts_with('/') || rest.is_empty() || rest.ends_with('/'))
}

#[must_use]
pub fn is_top_level(pointer: &str) -> bool {
    let pointer = pointer.strip_suffix('/').unwrap_or(pointer);
    pointer
        .strip_prefix('/')
        .is_some_and(|key| !key.is_empty() && !key.contains('/'))
}

#[must_use]
pub fn pattern_is_top_level(pattern: &str) -> bool {
    pattern
        .strip_suffix("/**")
        .is_some_and(|key| key.is_empty() || is_top_level(key))
}

#[must_use]
pub fn scenario_matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or(pattern == name, |prefix| name.starts_with(prefix))
}

#[must_use]
pub fn scorecard_rows(scorecard: &str) -> BTreeSet<&str> {
    scorecard
        .lines()
        .filter_map(|line| line.strip_prefix("| "))
        .filter_map(|line| line.split_once(" |"))
        .map(|(number, _)| number.trim())
        .filter(|number| number.parse::<u32>().is_ok())
        .collect()
}

#[must_use]
pub fn digest(text: &str) -> Value {
    json!({
        "prose": text.chars().count(),
        "sha256": crate::text::sha256_hex(text.as_bytes()),
    })
}

#[must_use]
#[track_caller]
pub fn pinned_reference(probe: &str) -> Option<PathBuf> {
    super::live::gate(probe)
}

#[must_use]
#[track_caller]
pub fn pinned_reference_native(probe: &str) -> Option<PathBuf> {
    super::live::gate_native(probe)
}

#[derive(Debug)]
pub struct RunDirectory(PathBuf);

impl RunDirectory {
    #[must_use]
    pub fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let directory = super::live::records()
            .join("runs")
            .join(format!("{label}-{}-{sequence}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap_or_else(|error| {
            panic!(
                "the run directory {} is created: {error}",
                directory.display()
            )
        });
        Self(directory)
    }

    #[must_use]
    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for RunDirectory {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Capture {
    pub script: &'static str,
    pub family: &'static [&'static str],
    pub arguments: &'static [&'static str],
}

impl Capture {
    fn command(&self) -> String {
        let driver: Vec<&str> = std::iter::once(self.script)
            .chain(self.family.iter().copied())
            .collect();
        super::manifest::load()
            .entries
            .iter()
            .find(|entry| {
                entry.driver.as_ref().is_some_and(|listed| {
                    listed.iter().map(String::as_str).eq(driver.iter().copied())
                })
            })
            .map_or_else(
                || driver.join(" "),
                |entry| format!("{} capture {}", super::manifest::REPIN, entry.corpus),
            )
    }

    #[must_use]
    pub fn run(&self, arguments: &[&OsStr]) -> Output {
        let root = repository();
        Command::new("python3")
            .arg(root.join(self.script))
            .args(self.family)
            .args(self.arguments)
            .args(arguments)
            .current_dir(&root)
            .env_remove("FORCE_COLOR")
            .output()
            .expect("python3 runs the capture script")
    }

    #[must_use]
    pub fn port(&self, arguments: &[&str], output: &Path) -> Value {
        let mut arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
        arguments.extend([OsStr::new("--output"), output.as_os_str()]);
        let capture = self.run(&arguments);
        assert!(
            capture.status.success(),
            "the port capture failed: {}",
            String::from_utf8_lossy(&capture.stderr)
        );
        serde_json::from_str(
            &std::fs::read_to_string(output).expect("the port capture is readable"),
        )
        .expect("the port capture parses")
    }

    pub fn check(&self, root: &Path, arguments: &[&str]) {
        let mut arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
        arguments.extend([
            OsStr::new("--check"),
            OsStr::new("--reference"),
            root.as_os_str(),
        ]);
        let output = self.run(&arguments);
        assert!(
            output.status.success(),
            "the pinned reference no longer answers what the corpus records; regenerate it with \
             `{}`: {}",
            self.command(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    pub fn recapture(
        &self,
        root: &Path,
        arguments: &[&OsStr],
        recaptured: &Path,
        committed: &Path,
    ) {
        let mut arguments = arguments.to_vec();
        arguments.extend([OsStr::new("--reference"), root.as_os_str()]);
        let output = self.run(&arguments);
        assert!(
            output.status.success(),
            "the reference capture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let read = |path: &Path| -> Value {
            serde_json::from_str(&std::fs::read_to_string(path).expect("the corpus is readable"))
                .expect("the corpus parses")
        };
        assert_eq!(
            read(recaptured),
            read(committed),
            "the pinned reference no longer answers what the committed corpus records; \
             regenerate it with `{}`",
            self.command()
        );
    }

    #[must_use]
    pub fn renormalizes(&self) -> bool {
        std::fs::read_to_string(repository().join(self.script))
            .is_ok_and(|source| source.contains("sensitivity.add_arguments(parser)"))
    }

    #[must_use]
    pub fn renormalize(&self, output: &Path) -> Value {
        let report = output.with_extension("normalization.json");
        let samples = super::sensitivity::samples()
            .map_or_else(|| "all".to_owned(), |samples| samples.to_string());
        let run = self.run(&[
            OsStr::new("--renormalize"),
            output.as_os_str(),
            OsStr::new("--mutate"),
            OsStr::new("all"),
            OsStr::new("--samples"),
            OsStr::new(&samples),
            OsStr::new("--report"),
            report.as_os_str(),
        ]);
        assert!(
            run.status.success(),
            "the renormalization of {} failed: {}",
            output.display(),
            String::from_utf8_lossy(&run.stderr)
        );
        serde_json::from_str(&std::fs::read_to_string(&report).expect("the report is readable"))
            .expect("the report parses")
    }

    #[track_caller]
    pub fn probe(&self, probe: &str) {
        if let Some(root) = pinned_reference(probe) {
            self.check(&root, &[]);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Accepted(&'static str),
    Gap,
}

pub trait Entry {
    fn covers(&self, scenario: &str, pointer: &str) -> bool;

    fn label(&self) -> String;

    fn scenarios(&self) -> &[&str] {
        &[]
    }

    fn count(&self) -> usize;

    fn counts_per_scenario(&self) -> bool {
        false
    }

    fn row(&self) -> &str;

    fn class(&self) -> Class;

    fn is_prose(&self) -> bool {
        false
    }

    fn audited(&self) -> Option<&str> {
        None
    }

    fn admit(&self, _reference: Option<&Value>, _port: Option<&Value>) -> Result<(), String> {
        Ok(())
    }

    fn problems(&self) -> Vec<String> {
        Vec::new()
    }
}

pub fn entries<E: Entry>(ledger: &[E]) -> impl Iterator<Item = &dyn Entry> {
    ledger.iter().map(|entry| entry as &dyn Entry)
}

#[derive(Debug)]
pub struct Divergence {
    pub scenarios: &'static [&'static str],
    pub pointer: &'static str,
    pub within: &'static [&'static str],
    pub count: usize,
    pub row: &'static str,
    pub class: Class,
    pub reason: &'static str,
}

impl Entry for Divergence {
    fn covers(&self, scenario: &str, pointer: &str) -> bool {
        self.scenarios.contains(&scenario)
            && pointer_within(self.pointer, pointer)
            && (self.within.is_empty()
                || self.within.iter().any(|pattern| {
                    let base = self.pointer.strip_suffix('/').unwrap_or(self.pointer);
                    pointer_matches(&format!("{base}{pattern}"), pointer)
                }))
    }

    fn label(&self) -> String {
        self.pointer.to_owned()
    }

    fn scenarios(&self) -> &[&str] {
        self.scenarios
    }

    fn count(&self) -> usize {
        self.count
    }

    fn row(&self) -> &str {
        self.row
    }

    fn class(&self) -> Class {
        self.class
    }

    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.scenarios.is_empty() || !self.pointer.starts_with('/') || self.reason.is_empty() {
            problems.push(format!(
                "the ledger entry for {} needs scenarios, a pointer and a reason",
                self.pointer
            ));
        }
        if is_top_level(self.pointer) && self.within.is_empty() {
            problems.push(format!(
                "the ledger entry for {} covers a whole top-level observation; list the \
                 sub-pointers it may cover in `within`",
                self.pointer
            ));
        }
        if self.within.iter().any(|pattern| !pattern.starts_with('/')) {
            problems.push(format!(
                "the ledger entry for {} has a `within` pattern that does not start with `/`",
                self.pointer
            ));
        }
        problems
    }
}

#[derive(Debug)]
pub struct FieldDivergence {
    pub suffix: &'static str,
    pub count: usize,
    pub row: &'static str,
    pub class: Class,
    pub reason: &'static str,
}

impl Entry for FieldDivergence {
    fn covers(&self, _scenario: &str, pointer: &str) -> bool {
        pointer_ends_with(self.suffix, pointer)
    }

    fn label(&self) -> String {
        self.suffix.to_owned()
    }

    fn count(&self) -> usize {
        self.count
    }

    fn counts_per_scenario(&self) -> bool {
        true
    }

    fn row(&self) -> &str {
        self.row
    }

    fn class(&self) -> Class {
        self.class
    }

    fn problems(&self) -> Vec<String> {
        if self.suffix.starts_with('/') && !self.reason.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "the ledger entry for {} needs a pointer suffix and a reason",
                self.suffix
            )]
        }
    }
}

#[derive(Debug)]
pub struct PatternDivergence {
    pub scenario: &'static str,
    pub pointer: &'static str,
    pub count: usize,
    pub row: &'static str,
    pub class: Class,
    pub reason: &'static str,
}

impl Entry for PatternDivergence {
    fn covers(&self, scenario: &str, pointer: &str) -> bool {
        scenario_matches(self.scenario, scenario) && pointer_matches(self.pointer, pointer)
    }

    fn label(&self) -> String {
        format!("{} {}", self.scenario, self.pointer)
    }

    fn count(&self) -> usize {
        self.count
    }

    fn row(&self) -> &str {
        self.row
    }

    fn class(&self) -> Class {
        self.class
    }

    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.pointer.starts_with('/') || self.reason.is_empty() || self.scenario.is_empty() {
            problems.push(format!(
                "the ledger entry for {} needs a scenario, a pointer and a reason",
                self.pointer
            ));
        }
        if pattern_is_top_level(self.pointer) {
            problems.push(format!(
                "the ledger entry for {} covers a whole top-level observation; name the \
                 sub-pointers it may cover",
                self.pointer
            ));
        }
        problems
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub low: f64,
    pub high: f64,
}

impl Band {
    pub const DEFAULT: Self = Self {
        low: 0.5,
        high: 2.0,
    };

    #[must_use]
    pub fn holds(self, reference: u64, port: u64) -> bool {
        #[allow(
            clippy::cast_precision_loss,
            reason = "a prose length is far below 2^52 code points"
        )]
        let (reference, port) = (reference as f64, port as f64);
        port >= self.low * reference && port <= self.high * reference
    }
}

#[derive(Debug)]
pub struct OwnProse {
    pub scenarios: &'static [&'static str],
    pub pointer: &'static str,
    pub count: usize,
    pub band: Band,
    pub directives: Option<&'static str>,
    pub row: &'static str,
    pub accepted: &'static str,
    pub reason: &'static str,
}

impl Entry for OwnProse {
    fn covers(&self, scenario: &str, pointer: &str) -> bool {
        self.scenarios
            .iter()
            .any(|pattern| scenario_matches(pattern, scenario))
            && pointer_matches(self.pointer, pointer)
    }

    fn label(&self) -> String {
        format!("own words {} {}", self.scenarios.join(","), self.pointer)
    }

    fn count(&self) -> usize {
        self.count
    }

    fn row(&self) -> &str {
        self.row
    }

    fn class(&self) -> Class {
        Class::Accepted(self.accepted)
    }

    fn is_prose(&self) -> bool {
        true
    }

    fn audited(&self) -> Option<&str> {
        self.directives
    }

    fn admit(&self, reference: Option<&Value>, port: Option<&Value>) -> Result<(), String> {
        let length = |value: Option<&Value>| {
            value
                .filter(|value| is_digest(value))
                .and_then(|value| value["prose"].as_u64())
        };
        let (Some(reference), Some(port)) = (length(reference), length(port)) else {
            return Err(
                "an own-words entry covers it, but both sides do not hold prose there; \
                        the difference is structural"
                    .to_owned(),
            );
        };
        if self.band.holds(reference, port) {
            Ok(())
        } else {
            Err(format!(
                "the port's prose is {port} code points, outside the band of {} to {} times the \
                 reference's {reference}",
                self.band.low, self.band.high
            ))
        }
    }

    fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !self.pointer.starts_with('/')
            || self.scenarios.is_empty()
            || self.scenarios.iter().any(|pattern| pattern.is_empty())
            || self.reason.is_empty()
        {
            problems.push(format!(
                "the own-words entry for {} needs scenarios, a pointer and a reason",
                self.pointer
            ));
        }
        if pattern_is_top_level(self.pointer) {
            problems.push(format!(
                "the own-words entry for {} covers a whole top-level observation; name the \
                 sub-pointers its digests sit at",
                self.pointer
            ));
        }
        if !(self.band.low > 0.0 && self.band.low <= 1.0 && self.band.high >= 1.0) {
            problems.push(format!(
                "the own-words entry for {} declares a band that excludes the reference's length",
                self.pointer
            ));
        }
        problems
    }
}

pub const AUDIT_ABBREVIATION: usize = 12;

pub fn assert_ledger<'l>(
    listed: &str,
    recorded: &BTreeMap<String, &Value>,
    ledger: impl IntoIterator<Item = &'l dyn Entry>,
) {
    let manifest = super::manifest::load();
    let listing = manifest
        .entry(listed)
        .unwrap_or_else(|| panic!("{listed} is not listed in {}", super::manifest::MANIFEST));
    let commit = listing.commit.as_deref().unwrap_or_default();
    let scorecard = super::figures::scorecard();
    let rows = scorecard_rows(&scorecard);
    let accepted = super::figures::accepted_divergences(&scorecard);
    let mut problems = Vec::new();
    for entry in ledger {
        let label = entry.label();
        problems.extend(entry.problems());
        if !rows.contains(entry.row()) {
            problems.push(format!(
                "the ledger entry for {label} names row {}, which docs/parity.md does not carry",
                entry.row()
            ));
        }
        match entry.class() {
            Class::Accepted(name) if !accepted.contains(name) => problems.push(format!(
                "the ledger entry for {label} stands on `{name}`, which docs/parity.md \
                 \"Accepted divergences\" does not carry"
            )),
            Class::Gap if entry.row() == listing.row => {
                problems.push(format!(
                    "row {} is what this corpus measures, so a difference it keeps is a gap to \
                     close or measured debt (`{} debt {listed}`), not a ledger entry: {label}",
                    listing.row,
                    super::manifest::REPIN
                ));
            }
            _ => {}
        }
        if let Some(missing) = entry
            .scenarios()
            .iter()
            .find(|scenario| !recorded.contains_key(**scenario))
        {
            problems.push(format!(
                "the ledger entry for {label} names scenario {missing}, which the corpus does not \
                 record"
            ));
        }
        if let Some(audited) = entry.audited()
            && (audited.len() != AUDIT_ABBREVIATION || !commit.starts_with(audited))
        {
            problems.push(format!(
                "the own-words entry for {label} was audited against {audited}, and the corpus is \
                 captured from {commit}: re-read the reference's directives at {commit} and \
                 restate the entry"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "the ledger of {listed} is unsound:\n  {}",
        problems.join("\n  ")
    );
}

type Differ<'l> = Box<dyn Fn(&Value, &Value) -> Vec<String> + 'l>;

pub struct Tally<'l> {
    listed: String,
    recorded: BTreeMap<String, Value>,
    entries: Vec<&'l dyn Entry>,
    reproduced: Vec<BTreeMap<String, usize>>,
    covered: Vec<BTreeSet<String>>,
    uncovered: Vec<Uncovered>,
    compared: BTreeSet<String>,
    figures: super::figures::Figures,
    observed: Vec<Observed>,
    differ: Differ<'l>,
    blind: &'l [super::sensitivity::Blind],
    normalization: Option<Value>,
    sensitivity_time: std::time::Duration,
}

struct Observed {
    scenario: String,
    reference: Value,
    port: Value,
    found: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Bucket {
    Entry(usize),
    Debt(String),
}

struct Uncovered {
    scenario: String,
    pointer: String,
    port: Option<Value>,
    report: String,
}

impl<'l> Tally<'l> {
    pub fn new(corpus: &str, entries: impl IntoIterator<Item = &'l dyn Entry>) -> Self {
        let listed = super::manifest::assert_replayed(corpus);
        let document: Value = serde_json::from_str(corpus).expect("the corpus parses");
        let recorded: BTreeMap<String, Value> = document
            .get("scenarios")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some((entry["name"].as_str()?.to_owned(), entry.clone())))
            .collect();
        let entries: Vec<&dyn Entry> = entries.into_iter().collect();
        Self {
            listed,
            recorded,
            reproduced: vec![BTreeMap::new(); entries.len()],
            covered: vec![BTreeSet::new(); entries.len()],
            entries,
            uncovered: Vec::new(),
            compared: BTreeSet::new(),
            figures: super::figures::Figures::default(),
            observed: Vec::new(),
            differ: Box::new(differences),
            blind: &[],
            normalization: None,
            sensitivity_time: std::time::Duration::ZERO,
        }
    }

    pub fn differ(&mut self, differ: impl Fn(&Value, &Value) -> Vec<String> + 'l) {
        self.differ = Box::new(differ);
    }

    pub fn blind(&mut self, blind: &'l [super::sensitivity::Blind]) {
        self.blind = blind;
    }

    pub fn answer<T: serde::Serialize>(
        &mut self,
        scenario: &str,
        path: &[&str],
        expected: &T,
        actual: Option<&T>,
    ) {
        let value = |answer: &T| serde_json::to_value(answer).expect("an answer serializes");
        let reference = nested(path, Some(value(expected)));
        let port = nested(path, actual.map(value));
        let found = (self.differ)(&reference, &port);
        self.record(scenario, &reference, &port, found);
    }

    #[must_use]
    pub fn listed(&self) -> &str {
        &self.listed
    }

    pub fn record(&mut self, scenario: &str, reference: &Value, port: &Value, found: Vec<String>) {
        let mut expected = (self.differ)(reference, port);
        let mut given = found.clone();
        expected.sort();
        given.sort();
        assert_eq!(
            given, expected,
            "{scenario}: the differences recorded are not what the replay's differ finds; \
             declare the function that finds them with `Tally::differ`, so the sensitivity \
             pass mutates through it"
        );
        self.observed.push(Observed {
            scenario: scenario.to_owned(),
            reference: reference.clone(),
            port: port.clone(),
            found: found.clone(),
        });
        self.figures.total += 1;
        self.compared.insert(scenario.to_owned());
        if found.is_empty() {
            self.figures.conformant += 1;
            return;
        }
        let mut decided = true;
        for pointer in found {
            let left = reference.pointer(&pointer);
            let right = port.pointer(&pointer);
            let covering = self
                .entries
                .iter()
                .position(|entry| entry.covers(scenario, &pointer));
            let admitted = covering.map(|index| (index, self.entries[index].admit(left, right)));
            match admitted {
                Some((index, Ok(()))) => {
                    let entry = self.entries[index];
                    *self.reproduced[index]
                        .entry(scenario.to_owned())
                        .or_default() += 1;
                    self.covered[index].insert(super::debt::generalize(&pointer));
                    match (entry.is_prose(), entry.class()) {
                        (true, _) => self.figures.prose_differences += 1,
                        (false, Class::Accepted(_)) => self.figures.accepted_differences += 1,
                        (false, Class::Gap) => {
                            self.figures.gap_differences += 1;
                            decided = false;
                        }
                    }
                }
                Some((index, Err(why))) => {
                    decided = false;
                    self.uncovered.push(Uncovered {
                        report: format!(
                            "{scenario} {pointer} ({}: {why})\n  reference: {}\n  port:      {}",
                            self.entries[index].label(),
                            quote(left),
                            quote(right)
                        ),
                        scenario: scenario.to_owned(),
                        port: right.cloned(),
                        pointer,
                    });
                }
                None => {
                    decided = false;
                    self.uncovered.push(Uncovered {
                        report: format!(
                            "{scenario} {pointer}\n  reference: {}\n  port:      {}",
                            quote(left),
                            quote(right)
                        ),
                        scenario: scenario.to_owned(),
                        port: right.cloned(),
                        pointer,
                    });
                }
            }
        }
        if decided {
            self.figures.accepted += 1;
        }
    }

    pub fn compare(
        &mut self,
        capture: &Capture,
        recorded: &BTreeMap<String, &Value>,
        replayed: &BTreeMap<String, &Value>,
        differ: impl Fn(&Value, &Value) -> Vec<String>,
    ) {
        let command = capture.command();
        assert_eq!(
            recorded.keys().collect::<Vec<_>>(),
            replayed.keys().collect::<Vec<_>>(),
            "the capture script declares other scenarios than the corpus records; recapture the \
             reference with `{command}`"
        );
        for (name, reference) in recorded {
            let port = replayed[name];
            assert_eq!(
                reference["scenario"], port["scenario"],
                "the capture script changed scenario {name} since the corpus was recorded; \
                 recapture the reference with `{command}`"
            );
            let found = differ(&reference["observed"], &port["observed"]);
            self.record(name, &reference["observed"], &port["observed"], found);
        }
    }

    pub fn conclude(mut self, heading: &str) {
        let mut debt = super::debt::Debt::load(&self.listed, heading);
        debt.retain_compared(|scenario| self.compared.contains(scenario));
        let mut unexplained = Vec::new();
        for difference in std::mem::take(&mut self.uncovered) {
            if debt.absorb_value(
                &difference.scenario,
                &difference.pointer,
                difference.port.as_ref(),
            ) {
                self.figures.gap_differences += 1;
            } else {
                unexplained.push(difference.report);
            }
        }
        let (stale, miscounted) = count_problems(&self.entries, &self.reproduced);
        let detail: Vec<Value> = self
            .entries
            .iter()
            .zip(self.reproduced.iter().zip(&self.covered))
            .map(|(entry, (reproduced, pointers))| {
                json!({
                    "label": entry.label(),
                    "row": entry.row(),
                    "declared": entry.count(),
                    "covered": reproduced,
                    "pointers": pointers,
                })
            })
            .collect();
        let figures = self.figures;
        println!(
            "{heading} {}/{} scenarios conformant, {} more at parity, {} ledgered differences \
             across {} entries and {} debt groups ({} accepted, {} gaps, {} own words; {} of \
             the gaps measured debt)",
            figures.conformant,
            figures.total,
            figures.accepted,
            figures.accepted_differences + figures.gap_differences + figures.prose_differences,
            self.entries.len(),
            debt.groups(),
            figures.accepted_differences,
            figures.gap_differences,
            figures.prose_differences,
            debt.covered(),
        );
        let recorded: BTreeMap<String, &Value> = self
            .recorded
            .iter()
            .map(|(name, value)| (name.clone(), value))
            .collect();
        let figures_detail = json!({
            "entries": detail,
            "debt": {"groups": debt.groups(), "covered": debt.covered()},
            "unexplained": unexplained,
            "stale": stale,
            "miscounted": miscounted,
        });
        let measured = super::figures::record(heading, &self.listed, figures, figures_detail);
        assert_ledger(&self.listed, &recorded, self.entries.iter().copied());
        assert!(
            unexplained.is_empty(),
            "the port departs from the corpus where no ledger entry or measured debt says it \
             may:\n{}",
            unexplained.join("\n")
        );
        assert!(
            stale.is_empty(),
            "these ledger entries no longer reproduce and should be removed: {stale:?}"
        );
        assert!(
            miscounted.is_empty(),
            "these ledger entries cover another number of differences than they declare; a \
             count that grew is a regression inside a ledgered area:\n  {}",
            miscounted.join("\n  ")
        );
        debt.assert_settled();
        super::figures::check(&measured);
        if !super::debt::measuring() {
            self.sensitivity(heading, &debt);
        }
    }

    fn account(
        &self,
        debt: &super::debt::Debt,
        scenario: &str,
        reference: &Value,
        port: &Value,
        found: &[String],
    ) -> Option<BTreeMap<Bucket, (usize, Option<String>)>> {
        let mut buckets: BTreeMap<Bucket, Vec<(String, Option<Value>)>> = BTreeMap::new();
        for pointer in found {
            let left = reference.pointer(pointer);
            let right = port.pointer(pointer);
            let covering = self
                .entries
                .iter()
                .position(|entry| entry.covers(scenario, pointer));
            let bucket = match covering {
                Some(index) if self.entries[index].admit(left, right).is_ok() => {
                    Bucket::Entry(index)
                }
                _ if debt.holds(scenario, pointer) => {
                    Bucket::Debt(super::debt::generalize(pointer))
                }
                _ => return None,
            };
            buckets
                .entry(bucket)
                .or_default()
                .push((pointer.clone(), right.cloned()));
        }
        Some(
            buckets
                .into_iter()
                .map(|(bucket, answers)| {
                    let pin = match &bucket {
                        Bucket::Debt(group) => debt.pin_of(scenario, group, &answers),
                        Bucket::Entry(_) => None,
                    };
                    (bucket, (answers.len(), pin))
                })
                .collect(),
        )
    }

    fn sensitivity(&self, heading: &str, debt: &super::debt::Debt) {
        use super::sensitivity::SEED;

        let started = std::time::Instant::now();
        let matrix = self.mutations(heading, debt, super::sensitivity::samples());
        let elapsed = self.sensitivity_time + started.elapsed();
        let row = super::manifest::load()
            .entry(&self.listed)
            .map(|entry| entry.row.clone());
        let mut document = matrix.document(heading, &self.listed, row.as_deref(), self.blind);
        if let Some(normalization) = &self.normalization {
            let (applied, erased) = super::sensitivity::erasures(normalization);
            println!(
                "{heading} normalization erased {erased} of {applied} raw mutations, seed \
                 {SEED:#018x}"
            );
            document["normalization"] = normalization.clone();
        }
        document["elapsedMs"] = json!(elapsed.as_millis());
        super::sensitivity::write(&document);
        println!(
            "{heading} sensitivity {}/{} mutations detected ({:.1}%), seed {SEED:#018x}, in \
             {elapsed:.1?}",
            matrix.detected(),
            matrix.applied(),
            matrix.rate() * 100.0
        );
        let problems = matrix.problems(self.blind);
        assert!(
            problems.is_empty(),
            "the sensitivity pass of `{heading}` over {} refuses the oracle (matrix under \
             target/parity/sensitivity/):\n  {}",
            self.listed,
            problems.join("\n  ")
        );
    }

    fn mutations(
        &self,
        heading: &str,
        debt: &super::debt::Debt,
        limit: Option<usize>,
    ) -> super::sensitivity::Matrix {
        use super::sensitivity::{Matrix, Mutation, Operator, SEED, mutate, rank, sites};

        let mut matrix = Matrix::default();
        for operator in Operator::ALL {
            let mut candidates: Vec<(u64, usize, String)> = Vec::new();
            for (index, observed) in self.observed.iter().enumerate() {
                for pointer in sites(&observed.port, operator) {
                    let key = rank(
                        SEED,
                        &[
                            &self.listed,
                            heading,
                            operator.name(),
                            &observed.scenario,
                            &pointer,
                        ],
                    );
                    candidates.push((key, index, pointer));
                }
            }
            matrix.sites.insert(operator, candidates.len());
            candidates.sort();
            if let Some(limit) = limit {
                candidates.truncate(limit);
            }
            let mutations = matrix.operators.entry(operator).or_default();
            for (_, index, pointer) in candidates {
                let observed = &self.observed[index];
                let Some(mutated) = mutate(&observed.port, operator, &pointer) else {
                    continue;
                };
                let before = self.account(
                    debt,
                    &observed.scenario,
                    &observed.reference,
                    &observed.port,
                    &observed.found,
                );
                let found = (self.differ)(&observed.reference, &mutated);
                let after = self.account(
                    debt,
                    &observed.scenario,
                    &observed.reference,
                    &mutated,
                    &found,
                );
                let detected = after.is_none() || after != before;
                let masked_by = if detected {
                    None
                } else {
                    self.masking(debt, observed, &pointer)
                };
                mutations.push(Mutation {
                    scenario: observed.scenario.clone(),
                    pointer,
                    detected,
                    masked_by,
                });
            }
        }
        matrix
    }

    fn masking(
        &self,
        debt: &super::debt::Debt,
        observed: &Observed,
        pointer: &str,
    ) -> Option<String> {
        observed
            .found
            .iter()
            .filter(|difference| {
                pointer_within(difference, pointer) || pointer_within(pointer, difference)
            })
            .find_map(|difference| {
                let left = observed.reference.pointer(difference);
                let right = observed.port.pointer(difference);
                let entry = self.entries.iter().find(|entry| {
                    entry.covers(&observed.scenario, difference) && entry.admit(left, right).is_ok()
                });
                match entry {
                    Some(entry) => Some(entry.label()),
                    None if debt.holds(&observed.scenario, difference) => Some(format!(
                        "debt {} {}",
                        observed.scenario,
                        super::debt::generalize(difference)
                    )),
                    None => None,
                }
            })
    }

    #[cfg(test)]
    pub(super) fn detached(listed: &str, entries: impl IntoIterator<Item = &'l dyn Entry>) -> Self {
        let entries: Vec<&dyn Entry> = entries.into_iter().collect();
        Self {
            listed: listed.to_owned(),
            recorded: BTreeMap::new(),
            reproduced: vec![BTreeMap::new(); entries.len()],
            covered: vec![BTreeSet::new(); entries.len()],
            entries,
            uncovered: Vec::new(),
            compared: BTreeSet::new(),
            figures: super::figures::Figures::default(),
            observed: Vec::new(),
            differ: Box::new(differences),
            blind: &[],
            normalization: None,
            sensitivity_time: std::time::Duration::ZERO,
        }
    }

    #[cfg(test)]
    pub(super) fn sensitivity_matrix(
        &self,
        debt: &super::debt::Debt,
        limit: Option<usize>,
    ) -> super::sensitivity::Matrix {
        self.mutations("test:", debt, limit)
    }
}

fn count_problems(
    entries: &[&dyn Entry],
    reproduced: &[BTreeMap<String, usize>],
) -> (Vec<String>, Vec<String>) {
    let mut stale = Vec::new();
    let mut miscounted = Vec::new();
    for (entry, reproduced) in entries.iter().zip(reproduced) {
        let declared = entry.count();
        let scenarios = entry.scenarios();
        if scenarios.is_empty() && entry.counts_per_scenario() {
            if reproduced.values().all(|covered| *covered == 0) {
                stale.push(entry.label());
            }
            for (scenario, covered) in reproduced {
                if *covered != 0 && *covered != declared {
                    miscounted.push(format!(
                        "{} declares {declared} differences in {scenario} and covered {covered}",
                        entry.label()
                    ));
                }
            }
        } else if scenarios.is_empty() {
            let covered: usize = reproduced.values().sum();
            if covered == 0 {
                stale.push(entry.label());
            } else if covered != declared {
                miscounted.push(format!(
                    "{} declares {declared} differences across the replay and covered {covered}",
                    entry.label()
                ));
            }
        } else {
            for scenario in scenarios {
                match reproduced.get(*scenario).copied().unwrap_or(0) {
                    0 => stale.push(format!("{scenario} {}", entry.label())),
                    covered if covered != declared => miscounted.push(format!(
                        "{} declares {declared} differences in {scenario} and covered {covered}",
                        entry.label()
                    )),
                    _ => {}
                }
            }
        }
    }
    (stale, miscounted)
}

fn quote(value: Option<&Value>) -> String {
    value.map_or_else(|| "<absent>".to_owned(), Value::to_string)
}

pub struct Replay<'a> {
    pub heading: &'a str,
    pub corpus: &'a str,
    pub capture: &'a Capture,
    pub port: &'a [&'a str],
    pub output: &'a Path,
}

impl Replay<'_> {
    pub fn run<'l>(&self, entries: impl IntoIterator<Item = &'l dyn Entry>) {
        self.run_blind(entries, &[]);
    }

    pub fn run_blind<'l>(
        &self,
        entries: impl IntoIterator<Item = &'l dyn Entry>,
        blind: &'l [super::sensitivity::Blind],
    ) {
        let mut tally = Tally::new(self.corpus, entries);
        tally.blind(blind);
        let corpus: Value = serde_json::from_str(self.corpus).expect("the corpus parses");
        let recorded = scenarios(&corpus);
        assert!(
            !recorded.is_empty(),
            "{} holds no scenarios, so the replay would compare nothing",
            tally.listed()
        );
        let renormalizes = self.capture.renormalizes();
        let mut port: Vec<&str> = self.port.to_vec();
        if renormalizes {
            port.push("--raw");
        }
        let replayed = self.capture.port(&port, self.output);
        tally.compare(self.capture, &recorded, &scenarios(&replayed), differences);
        if renormalizes && !super::debt::measuring() {
            let started = std::time::Instant::now();
            tally.normalization = Some(self.capture.renormalize(self.output));
            tally.sensitivity_time += started.elapsed();
        }
        tally.conclude(self.heading);
    }
}
