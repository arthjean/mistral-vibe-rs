use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use sha2::{Digest as _, Sha256};

use super::live::records;
use super::replay::repository;
use super::{PREVIOUS_COMMIT, REFERENCE_COMMIT};

const WIDTH: usize = 8;

const PROSE_WORDS: usize = 4;

const LICENSING: &str = "crates/vibe-core/tests/licensing";

const STANDARD_TEXTS: [&str; 1] = ["LICENSE"];

struct Word {
    start: usize,
    end: usize,
    line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Run {
    file: String,
    line: usize,
    first: u64,
    words: usize,
    start: usize,
}

impl Run {
    fn key(&self) -> (String, u64, usize) {
        (self.file.clone(), self.first, self.words)
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.file == other.file
            && self.start < other.start + other.words
            && other.start < self.start + self.words
    }
}

fn judge<'r>(
    found: &'r [Run],
    prior: Option<&[Run]>,
    listed: &BTreeMap<(String, u64, usize), usize>,
) -> (Vec<&'r Run>, Vec<String>) {
    let mut remaining = listed.clone();
    let mut admitted_prior = Vec::new();
    for run in prior.unwrap_or(found) {
        if let Some(count) = remaining.get_mut(&run.key())
            && *count > 0
        {
            *count -= 1;
            admitted_prior.push(run);
        }
    }
    let stale = remaining
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|((file, first, words), _)| format!("{file}\t{first:016x}\t{words}"))
        .collect();
    let mut budget = listed.clone();
    let unlisted = found
        .iter()
        .filter(|run| {
            if let Some(count) = budget.get_mut(&run.key())
                && *count > 0
            {
                *count -= 1;
                return false;
            }
            prior.is_none() || !recuts(run, &admitted_prior)
        })
        .collect();
    (unlisted, stale)
}

fn recuts(run: &Run, prior: &[&Run]) -> bool {
    let mut spans: Vec<(usize, usize)> = prior
        .iter()
        .filter(|known| known.overlaps(run))
        .map(|known| (known.start, known.start + known.words))
        .collect();
    if spans.is_empty() {
        return false;
    }
    spans.sort_unstable();
    let end = run.start + run.words;
    let mut cursor = run.start;
    let mut covered = 0;
    for (begin, finish) in spans {
        let (begin, finish) = (begin.max(cursor), finish.min(end));
        if finish > begin {
            covered += finish - begin;
            cursor = finish;
        }
    }
    run.words.saturating_sub(covered) < WIDTH
}

fn words(text: &str) -> Vec<Word> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut line = 1;
    let mut start: Option<(usize, usize)> = None;
    for (index, &byte) in bytes.iter().enumerate() {
        let escaped = matches!(byte, b'n' | b'r' | b't') && index > 0 && bytes[index - 1] == b'\\';
        let word = byte.is_ascii_alphanumeric() && !escaped;
        match (word, start) {
            (true, None) => start = Some((index, line)),
            (false, Some((begin, at))) => {
                found.push(Word {
                    start: begin,
                    end: index,
                    line: at,
                });
                start = None;
            }
            _ => {}
        }
        if byte == b'\n' {
            line += 1;
        }
    }
    if let Some((begin, at)) = start {
        found.push(Word {
            start: begin,
            end: bytes.len(),
            line: at,
        });
    }
    found
}

fn digest(text: &str, words: &[Word], buffer: &mut String) -> u64 {
    buffer.clear();
    for (index, word) in words.iter().enumerate() {
        if index > 0 {
            buffer.push(' ');
        }
        buffer.extend(
            text[word.start..word.end]
                .chars()
                .map(|c| c.to_ascii_lowercase()),
        );
    }
    let hash = Sha256::digest(buffer.as_bytes());
    let mut first = [0; 8];
    first.copy_from_slice(&hash[..8]);
    u64::from_be_bytes(first)
}

fn plain(token: &str) -> bool {
    let token = token
        .trim_start_matches(['(', '[', '{', '<', '*', '_'])
        .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '*', '_']);
    if token.is_empty()
        || token.starts_with(['"', '\'', '`'])
        || token.ends_with(['"', '\'', '`'])
        || !token
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '-')
        || !token.starts_with(|c: char| c.is_ascii_alphabetic())
        || !token.ends_with(|c: char| c.is_ascii_alphabetic())
        || token.contains("--")
        || token.contains("''")
    {
        return false;
    }
    let letters: Vec<char> = token.chars().filter(char::is_ascii_alphabetic).collect();
    let rest_lower = letters[1..].iter().all(char::is_ascii_lowercase);
    let all_upper = letters.iter().all(char::is_ascii_uppercase);
    rest_lower || all_upper
}

fn is_prose(span: &str) -> bool {
    let tokens: Vec<&str> = span
        .split_whitespace()
        .filter(|token| !token.contains("://"))
        .collect();
    let plain = tokens.iter().filter(|token| plain(token)).count();
    plain >= PROSE_WORDS && plain * 2 >= tokens.len()
}

fn runs(file: &str, text: &str, set: &[u64]) -> Vec<Run> {
    let words = words(text);
    if words.len() < WIDTH {
        return Vec::new();
    }
    let mut buffer = String::new();
    let matched: Vec<Option<u64>> = (0..=words.len() - WIDTH)
        .map(|start| {
            let value = digest(text, &words[start..start + WIDTH], &mut buffer);
            set.binary_search(&value).ok().map(|_| value)
        })
        .collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < matched.len() {
        let Some(first) = matched[index] else {
            index += 1;
            continue;
        };
        let begin = index;
        while index < matched.len() && matched[index].is_some() {
            index += 1;
        }
        let last = index - 1 + WIDTH - 1;
        let span = &text[words[begin].start..words[last].end];
        if is_prose(span) {
            found.push(Run {
                file: file.to_owned(),
                line: words[begin].line,
                first,
                words: index - begin + WIDTH - 1,
                start: begin,
            });
        }
    }
    found
}

fn digest_set(root: &Path, commit: &str) -> Vec<u64> {
    let short = &commit[..12];
    let path = root.join(LICENSING).join(format!("shingles-{short}.bin"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "{} is unreadable ({error}); generate it with `python3 scripts/parity/repin.py \
             shingles {commit}`",
            path.display()
        )
    });
    assert!(
        !bytes.is_empty() && bytes.len().is_multiple_of(8) && bytes.len() <= 4 * 1024 * 1024,
        "{} is not a set of 64-bit digests of at most 4 MB; regenerate it with `python3 \
         scripts/parity/repin.py shingles {commit}`",
        path.display()
    );
    let set: Vec<u64> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| u64::from_be_bytes(*chunk))
        .collect();
    assert!(
        set.windows(2).all(|pair| pair[0] < pair[1]),
        "{} is not sorted and distinct; regenerate it",
        path.display()
    );
    set
}

fn third_party_layer(root: &Path, commit: &str, reference: &[u64]) -> Vec<u64> {
    let short = &commit[..12];
    let path = root
        .join(LICENSING)
        .join(format!("third-party-{short}.json"));
    let regenerate =
        format!("regenerate it with `python3 scripts/parity/repin.py shingles {commit}`");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is unreadable ({error}); {regenerate}", path.display()));
    let layer: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not JSON ({error}); {regenerate}", path.display()));
    let problems = layer_problems(&layer, commit, reference);
    assert!(
        problems.is_empty(),
        "{} is not the third-party layer of {short}; {regenerate}:\n{}",
        path.display(),
        problems.join("\n")
    );
    third_party_digests(&layer)
}

fn third_party_digests(layer: &serde_json::Value) -> Vec<u64> {
    let mut values: Vec<u64> = layer["digests"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(digest, _)| u64::from_str_radix(digest, 16).ok())
        .collect();
    values.sort_unstable();
    values
}

fn layer_problems(layer: &serde_json::Value, commit: &str, reference: &[u64]) -> Vec<String> {
    let mut problems = Vec::new();
    if layer["schemaVersion"] != 1 {
        problems.push("its schemaVersion is not 1".to_owned());
    }
    if layer["commit"] != commit {
        problems.push(format!("it names the commit {}", layer["commit"]));
    }
    let lock = layer["uvLockSha256"].as_str().unwrap_or_default();
    if lock.len() != 64 || !lock.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        problems.push("it names no uv.lock digest".to_owned());
    }
    if layer["measuredOn"]["platform"]
        .as_str()
        .is_none_or(str::is_empty)
    {
        problems.push("it names no platform it was measured on".to_owned());
    }
    let read: Vec<&str> = layer["distributions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    let Some(digests) = layer["digests"].as_object() else {
        problems.push("it holds no digests object".to_owned());
        return problems;
    };
    for (digest, labels) in digests {
        let value = (digest.len() == 16)
            .then(|| u64::from_str_radix(digest, 16).ok())
            .flatten();
        let Some(value) = value else {
            problems.push(format!("`{digest}` is not a 64-bit digest in hexadecimal"));
            continue;
        };
        if reference.binary_search(&value).is_err() {
            problems.push(format!("{digest} is not a digest of the reference's prose"));
        }
        let labels: Vec<&str> = labels
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        if labels.is_empty() || labels.iter().any(|label| !read.contains(label)) {
            problems.push(format!(
                "{digest} is attributed to {labels:?}, not to distributions the layer read"
            ));
        }
    }
    problems
}

fn subtract(reference: &[u64], layer: &[u64]) -> Vec<u64> {
    reference
        .iter()
        .copied()
        .filter(|value| layer.binary_search(value).is_err())
        .collect()
}

fn tracked(root: &Path) -> Vec<String> {
    let listing = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .expect("git runs, which the guard needs to know what is tracked");
    assert!(
        listing.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&listing.stderr)
    );
    String::from_utf8(listing.stdout)
        .expect("tracked paths are UTF-8")
        .split('\0')
        .filter(|name| {
            !name.is_empty() && !name.starts_with(LICENSING) && !STANDARD_TEXTS.contains(name)
        })
        .map(str::to_owned)
        .collect()
}

fn scan(root: &Path, files: &[String], set: &[u64]) -> Vec<Run> {
    let workers = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let chunk = files.len().div_ceil(workers).max(1);
    let mut found: Vec<Run> = std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .filter_map(|file| {
                            let bytes = std::fs::read(root.join(file)).ok()?;
                            let text = String::from_utf8(bytes).ok()?;
                            (!text.contains('\0')).then(|| runs(file, &text, set))
                        })
                        .flatten()
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("a scan thread finishes"))
            .collect()
    });
    found.sort();
    found
}

fn baseline(root: &Path) -> BTreeMap<(String, u64, usize), usize> {
    let path = root.join(LICENSING).join("baseline.txt");
    let text = std::fs::read_to_string(&path).expect("the licensing baseline is committed");
    let mut entries = BTreeMap::new();
    for (number, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split('\t');
        let parsed = (|| {
            let file = fields.next()?.to_owned();
            let first = u64::from_str_radix(fields.next()?, 16).ok()?;
            let words = fields.next()?.parse().ok()?;
            fields.next().is_none().then_some((file, first, words))
        })();
        let key = parsed.unwrap_or_else(|| {
            panic!(
                "{}:{} is not `<file>\\t<first shingle>\\t<words>`",
                path.display(),
                number + 1
            )
        });
        *entries.entry(key).or_default() += 1;
    }
    entries
}

fn render(runs: &[Run]) -> String {
    let mut text = String::new();
    for run in runs {
        let _ = writeln!(text, "{}\t{:016x}\t{}", run.file, run.first, run.words);
    }
    text
}

#[test]
fn no_tracked_file_shares_prose_with_the_reference_outside_the_baseline() {
    let started = Instant::now();
    let root = repository();
    let reference = digest_set(&root, REFERENCE_COMMIT);
    let layer = third_party_layer(&root, REFERENCE_COMMIT, &reference);
    let set = subtract(&reference, &layer);
    let files = tracked(&root);
    let found = scan(&root, &files, &set);

    let measured = records().join("licensing");
    if std::fs::create_dir_all(&measured).is_ok() {
        let _ = std::fs::write(measured.join("baseline.txt"), render(&found));
    }

    let prior = (!PREVIOUS_COMMIT.is_empty())
        .then(|| scan(&root, &files, &digest_set(&root, PREVIOUS_COMMIT)));
    let listed = baseline(&root);
    let (unlisted, stale) = judge(&found, prior.as_deref(), &listed);

    println!(
        "licensing guard: {} tracked files, {} reference shingles less {} a locked third-party \
         distribution ships, {} shared runs, {} unlisted, {} stale, in {:.1?}",
        files.len(),
        reference.len(),
        layer.len(),
        found.len(),
        unlisted.len(),
        stale.len(),
        started.elapsed()
    );
    assert!(
        unlisted.is_empty(),
        "these tracked files share runs of prose with the reference at {} that \
         {LICENSING}/baseline.txt does not list; rewrite them in original words (NOTICE), and \
         ledger a user-visible message under Accepted divergences in docs/parity.md. A run counts \
         when at least half of its tokens, and {PROSE_WORDS} of them, are plain words. While \
         PREVIOUS_COMMIT is set, a run is also admitted when it re-cuts a listed one, and the \
         change that clears it commits the measured baseline and drops the previous digest set:\n{}",
        &REFERENCE_COMMIT[..12],
        unlisted
            .iter()
            .map(|run| format!("{}:{} shares a {}-word run", run.file, run.line, run.words))
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        stale.is_empty(),
        "these lines of {LICENSING}/baseline.txt no longer occur; remove them, since the \
         baseline only shrinks (the measured baseline is in {}):\n{}",
        measured.join("baseline.txt").display(),
        stale.join("\n")
    );
}

#[test]
fn the_normalization_matches_the_one_the_digest_set_was_built_with() {
    let text = "Hello, World!\\nA small gray heron waits beside the still pond";
    let found = words(text);
    let normalized: Vec<String> = found
        .iter()
        .map(|word| text[word.start..word.end].to_ascii_lowercase())
        .collect();
    assert_eq!(
        normalized,
        [
            "hello", "world", "a", "small", "gray", "heron", "waits", "beside", "the", "still",
            "pond"
        ]
    );
    let mut buffer = String::new();
    let first = digest(text, &found[..WIDTH], &mut buffer);
    assert_eq!(buffer, "hello world a small gray heron waits beside");
    assert_eq!(first, 0x57cc_f5a6_b303_609d_u64, "{first:016x}");
}

#[test]
fn a_run_of_identifiers_is_not_prose() {
    assert!(!is_prose(
        "`session/turn/start` `session/turn/cancel` `max_tokens` https://example.com/a b c"
    ));
    assert!(!is_prose(
        r#""temperature", "model", "top_p", "max_tokens", "stop""#
    ));
    assert!(is_prose(
        "Set the limit before the model answers, or the reply is cut"
    ));
    assert!(is_prose(
        "Returns the `session_id` of the session the turn belongs to"
    ));
}

#[test]
fn consecutive_shared_shingles_form_one_run() {
    let text = "amber birch cedar dahlia elm fern gorse hazel iris juniper";
    let all = words(text);
    let mut buffer = String::new();
    let mut set: Vec<u64> = (0..=all.len() - WIDTH)
        .map(|start| digest(text, &all[start..start + WIDTH], &mut buffer))
        .collect();
    set.sort_unstable();
    let found = runs("sample.md", text, &set);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].words, 10);
    assert_eq!(found[0].line, 1);
}

fn run(file: &str, first: u64, words: usize, start: usize) -> Run {
    Run {
        file: file.to_owned(),
        line: 1,
        first,
        words,
        start,
    }
}

#[test]
fn a_transition_admits_a_recut_of_a_listed_run_and_nothing_else() {
    let listed = BTreeMap::from([(("a.rs".to_owned(), 1, 10), 1)]);
    let prior = [run("a.rs", 1, 10, 100)];
    let recut = run("a.rs", 7, 12, 104);
    let fresh = run("a.rs", 8, 9, 300);
    let elsewhere = run("b.rs", 9, 12, 104);
    let found = [recut.clone(), fresh.clone(), elsewhere.clone()];
    let (unlisted, stale) = judge(&found, Some(&prior), &listed);
    assert_eq!(unlisted, [&fresh, &elsewhere]);
    assert!(
        stale.is_empty(),
        "staleness is measured at the previous commit"
    );

    let (_, stale) = judge(&found, Some(&[]), &listed);
    assert_eq!(stale, ["a.rs\t0000000000000001\t10"]);
}

#[test]
fn a_transition_refuses_a_run_that_grows_past_a_listed_run_by_a_shingle() {
    let listed = BTreeMap::from([(("a.rs".to_owned(), 1, 10), 1)]);
    let prior = [run("a.rs", 1, 10, 100)];
    let recut = run("a.rs", 7, 17, 100);
    let grown = run("a.rs", 8, 18, 100);
    let (unlisted, _) = judge(std::slice::from_ref(&recut), Some(&prior), &listed);
    assert!(unlisted.is_empty(), "{unlisted:?}");
    let (unlisted, _) = judge(std::slice::from_ref(&grown), Some(&prior), &listed);
    assert_eq!(unlisted, [&grown]);
}

#[test]
fn a_transition_admits_a_listed_line_only_as_often_as_it_counts() {
    let listed = BTreeMap::from([(("a.rs".to_owned(), 1, 10), 1)]);
    let original = run("a.rs", 1, 10, 100);
    let pasted = run("a.rs", 1, 10, 500);
    let prior = [original.clone(), pasted.clone()];
    let found = [original, pasted.clone()];
    let (unlisted, stale) = judge(&found, Some(&prior), &listed);
    assert_eq!(unlisted, [&pasted]);
    assert!(stale.is_empty(), "{stale:?}");
}

#[test]
fn outside_a_transition_only_a_listed_run_is_admitted() {
    let listed = BTreeMap::from([(("a.rs".to_owned(), 1, 10), 1)]);
    let recut = run("a.rs", 7, 12, 104);
    let (unlisted, stale) = judge(std::slice::from_ref(&recut), None, &listed);
    assert_eq!(unlisted, [&recut]);
    assert_eq!(stale, ["a.rs\t0000000000000001\t10"]);
}

fn sample_layer(digests: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": 1,
        "commit": REFERENCE_COMMIT,
        "uvLockSha256": "0".repeat(64),
        "measuredOn": {"platform": "linux-x86_64", "python": "3.12.15"},
        "distributions": ["httpx2==2.16.0", "pydantic==2.13.4"],
        "digests": digests,
    })
}

#[test]
fn a_run_a_locked_distribution_also_ships_is_not_the_reference_s() {
    let text = "every lantern along the quiet harbor glowed until dawn returned";
    let all = words(text);
    let mut buffer = String::new();
    let shingles: Vec<u64> = (0..=all.len() - WIDTH)
        .map(|start| digest(text, &all[start..start + WIDTH], &mut buffer))
        .collect();
    let mut reference = shingles.clone();
    reference.sort_unstable();
    let shipped = shingles[1];
    let layer = sample_layer(serde_json::json!({ format!("{shipped:016x}"): ["httpx2==2.16.0"] }));
    assert!(layer_problems(&layer, REFERENCE_COMMIT, &reference).is_empty());
    let set = subtract(&reference, &third_party_digests(&layer));
    let found: Vec<(usize, usize)> = runs("sample.md", text, &set)
        .iter()
        .map(|run| (run.start, run.words))
        .collect();
    assert_eq!(found, [(0, 8), (2, 8)]);
    assert!(runs("sample.md", text, &subtract(&reference, &reference)).is_empty());
}

const LIBRARY_MESSAGES: [&str; 2] = ["pydantic==", "httpx2=="];

#[test]
fn an_empty_layer_fails_on_the_library_messages_and_nothing_else() {
    let root = repository();
    let reference = digest_set(&root, REFERENCE_COMMIT);
    let path = root
        .join(LICENSING)
        .join(format!("third-party-{}.json", &REFERENCE_COMMIT[..12]));
    let layer: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("the layer is readable"))
            .expect("the layer parses");
    let shipped = |value: u64| -> Vec<&str> {
        layer["digests"][format!("{value:016x}")]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect()
    };
    let files = tracked(&root);
    let subtracted = subtract(
        &reference,
        &third_party_layer(&root, REFERENCE_COMMIT, &reference),
    );
    let admitted: BTreeSet<_> = scan(&root, &files, &subtracted)
        .iter()
        .map(Run::key)
        .collect();
    let unlayered = scan(&root, &files, &subtract(&reference, &[]));
    let only_without: Vec<&Run> = unlayered
        .iter()
        .filter(|run| !admitted.contains(&run.key()))
        .collect();
    assert!(
        !only_without.is_empty(),
        "without its third-party layer the guard fails on nothing more, so the layer no longer \
         subtracts a library message any tracked file reproduces"
    );
    let mut buffer = String::new();
    let foreign: Vec<String> = only_without
        .iter()
        .filter(|run| {
            let text = std::fs::read_to_string(root.join(&run.file)).expect("a tracked file");
            let all = words(&text);
            let distributions: BTreeSet<&str> = (run.start..=run.start + run.words - WIDTH)
                .flat_map(|start| shipped(digest(&text, &all[start..start + WIDTH], &mut buffer)))
                .collect();
            !distributions.iter().any(|distribution| {
                LIBRARY_MESSAGES
                    .iter()
                    .any(|library| distribution.starts_with(library))
            })
        })
        .map(|run| format!("{}:{} ({} words)", run.file, run.line, run.words))
        .collect();
    assert!(
        foreign.is_empty(),
        "without its third-party layer the guard fails on runs no `pydantic` or `httpx2` \
         message accounts for:\n{}",
        foreign.join("\n")
    );
}

#[test]
fn a_layer_generated_against_something_else_is_refused() {
    let reference = [1_u64, 2, 3];
    let foreign = sample_layer(serde_json::json!({ format!("{:016x}", 9): ["httpx2==2.16.0"] }));
    let unread = sample_layer(serde_json::json!({ format!("{:016x}", 2): ["requests==2.0"] }));
    let mut moved = sample_layer(serde_json::json!({}));
    moved["commit"] = serde_json::json!(PREVIOUS_COMMIT);
    moved["uvLockSha256"] = serde_json::json!("");
    for (layer, expected) in [
        (foreign, "is not a digest of the reference's prose"),
        (unread, "not to distributions the layer read"),
        (moved, "it names the commit"),
    ] {
        let problems = layer_problems(&layer, REFERENCE_COMMIT, &reference);
        assert!(
            problems.iter().any(|problem| problem.contains(expected)),
            "{problems:?}"
        );
    }
}
