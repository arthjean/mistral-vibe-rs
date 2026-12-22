use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const SCORECARD: &str = "docs/parity.md";
const SECTION: &str = "## Accepted divergences";

const SCANNED_ROOTS: [&str; 2] = ["crates", "scripts"];
const SCANNED_EXTENSIONS: [&str; 4] = ["rs", "py", "json", "toml"];

const PATH_PREFIXES: [&str; 3] = ["crates/", "scripts/", "docs/"];
const ROOT_FILES: [&str; 2] = ["CHANGELOG.md", "NOTICE"];

const LIST_SEPARATORS: [&str; 5] = [", ", " and ", ", and ", " or ", ", or "];
const PLACED_IN: &str = " in ";

const MINIMUM_SEGMENT: usize = 4;

const EVIDENCE_OUTSIDE_THE_REPOSITORY: [(&str, &str); 1] = [(
    "A third-party score weighing description text",
    "the row's measurement is a byte count taken in the reference checkout, which `NOTICE` keeps \
     out of this repository",
)];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

fn ledger_rows(document: &str) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut inside = false;
    for line in document.lines() {
        if line.starts_with("## ") {
            inside = line.trim() == SECTION;
            continue;
        }
        if !inside || !line.starts_with('|') {
            continue;
        }
        let cells = line
            .trim_matches('|')
            .split(" | ")
            .map(str::trim)
            .collect::<Vec<_>>();
        if cells.len() < 3 || cells[0] == "Part" || cells[0].starts_with("---") {
            continue;
        }
        let evidence = if cells[2].starts_with("Same as above") {
            let inherited = rows
                .last()
                .map(|(_, previous): &(String, String)| previous.clone())
                .unwrap_or_default();
            format!("{inherited} {}", cells[2])
        } else {
            cells[2].to_owned()
        };
        rows.push((cells[0].to_owned(), evidence));
    }
    rows
}

fn backticked(cell: &str) -> Vec<String> {
    cell.split('`')
        .skip(1)
        .step_by(2)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn placements(cell: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = cell.split('`').collect();
    let mut placed = Vec::new();
    let mut list: Vec<String> = Vec::new();
    for index in (1..parts.len()).step_by(2) {
        if index + 1 >= parts.len() {
            break;
        }
        let token = parts[index].trim();
        let before = parts[index - 1];
        if let Some(path) = repository_path(token) {
            if before == PLACED_IN {
                placed.extend(list.drain(..).map(|symbol| (symbol, path.clone())));
            }
            list.clear();
            continue;
        }
        if token.is_empty() || token.starts_with("vibe/") || token.starts_with('/') {
            list.clear();
            continue;
        }
        if list.is_empty() || !LIST_SEPARATORS.contains(&before) {
            list.clear();
        }
        list.push(token.to_owned());
    }
    placed
}

fn repository_path(token: &str) -> Option<String> {
    let path = token.split(':').next().unwrap_or(token).trim();
    if ROOT_FILES.contains(&path) {
        return Some(path.to_owned());
    }
    PATH_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
        .then(|| path.to_owned())
}

fn segments(token: &str) -> Vec<String> {
    token
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|segment| segment.len() >= MINIMUM_SEGMENT)
        .filter(|segment| {
            segment
                .chars()
                .next()
                .is_some_and(|first| first.is_alphabetic() || first == '_')
        })
        .map(str::to_owned)
        .collect()
}

fn scanned_sources(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending: Vec<PathBuf> = SCANNED_ROOTS.iter().map(|entry| root.join(entry)).collect();
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let skipped = matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("target" | "__pycache__" | ".git")
                );
                if !skipped {
                    pending.push(path);
                }
                continue;
            }
            let extension = path.extension().and_then(|value| value.to_str());
            if extension.is_some_and(|value| SCANNED_EXTENSIONS.contains(&value)) {
                found.push(path);
            }
        }
    }
    found
}

fn collect_words(contents: &str, words: &mut BTreeSet<String>) {
    for word in contents.split(|character: char| !character.is_alphanumeric() && character != '_') {
        if word.len() >= MINIMUM_SEGMENT {
            words.insert(word.to_owned());
        }
    }
}

fn source_vocabulary(root: &Path) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    for path in scanned_sources(root) {
        if let Ok(contents) = fs::read_to_string(&path) {
            collect_words(&contents, &mut words);
        }
    }
    words
}

fn file_vocabulary(path: &Path) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(next) = pending.pop() {
        if next.is_dir() {
            if let Ok(entries) = fs::read_dir(&next) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else if let Ok(contents) = fs::read_to_string(&next) {
            collect_words(&contents, &mut words);
        }
    }
    words
}

#[derive(Debug, Default)]
struct Findings {
    unresolved: Vec<String>,
    unevidenced: Vec<String>,
}

fn resolve(rows: &[(String, String)], root: &Path, vocabulary: &BTreeSet<String>) -> Findings {
    let mut findings = Findings::default();
    let Findings {
        unresolved,
        unevidenced,
    } = &mut findings;
    let mut files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (part, evidence) in rows {
        for (symbol, path) in placements(evidence) {
            let full = root.join(&path);
            let known = segments(&symbol)
                .iter()
                .all(|segment| vocabulary.contains(segment));
            if !full.exists() || !known {
                continue;
            }
            let words = files
                .entry(path.clone())
                .or_insert_with(|| file_vocabulary(&full));
            let absent = segments(&symbol)
                .into_iter()
                .filter(|segment| !words.contains(segment))
                .collect::<Vec<_>>();
            if !absent.is_empty() {
                unresolved.push(format!(
                    "{part}: `{symbol}` is cited in `{path}`, which does not carry {absent:?}"
                ));
            }
        }
        let mut checked = 0usize;
        for token in backticked(evidence) {
            if token.starts_with("vibe/") || token.starts_with('/') {
                continue;
            }
            if token.len() >= 7 && token.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            if let Some(path) = repository_path(&token) {
                checked += 1;
                if !root.join(&path).exists() {
                    unresolved.push(format!("{part}: `{path}` no longer exists"));
                }
                continue;
            }
            let missing = segments(&token)
                .into_iter()
                .filter(|segment| !vocabulary.contains(segment))
                .collect::<Vec<_>>();
            if segments(&token).is_empty() {
                continue;
            }
            checked += 1;
            if !missing.is_empty() {
                unresolved.push(format!(
                    "{part}: `{token}` names {missing:?}, which no source carries any more"
                ));
            }
        }
        let exempt = EVIDENCE_OUTSIDE_THE_REPOSITORY
            .iter()
            .any(|(row, _)| row == part);
        match (checked, exempt) {
            (0, false) => unevidenced.push(part.clone()),
            (0, true) => {}
            (_, true) => unresolved.push(format!(
                "{part}: listed as evidenced outside the repository, but it now names something \
                 this repository holds, so the exemption is stale"
            )),
            (_, false) => {}
        }
    }
    findings
}

#[test]
fn every_accepted_divergence_still_names_evidence_that_exists() {
    let root = repo_root();
    let document = fs::read_to_string(root.join(SCORECARD)).expect("the scorecard is readable");
    let rows = ledger_rows(&document);
    assert!(
        rows.len() >= 30,
        "the accepted-divergences table holds {} rows, which is fewer than it ever had; the \
         parser or the section moved",
        rows.len()
    );
    let findings = resolve(&rows, &root, &source_vocabulary(&root));

    assert!(
        findings.unevidenced.is_empty(),
        "these accepted divergences name no resolvable evidence: {:?}. A row without an artifact \
         is a decision nothing enforces",
        findings.unevidenced
    );
    assert!(
        findings.unresolved.is_empty(),
        "these accepted divergences point at evidence that no longer exists:\n{}",
        findings.unresolved.join("\n")
    );
    println!(
        "parity ledger: {} accepted divergences, every pointer resolves",
        rows.len()
    );
}

#[test]
fn a_row_whose_evidence_disappeared_is_reported() {
    let root = repo_root();
    let vocabulary = source_vocabulary(&root);
    let removed = format!("Removed{}Workspace", "FromThe");
    let document = format!(
        "\
## Accepted divergences

| Part | Reason | Evidence |
|---|---|---|
| A deleted file | reason | `crates/vibe-core/src/nothing_here.rs` |
| A deleted symbol | reason | `{removed}` in `crates/vibe-core/src/parity.rs` |
| A row with no artifact | reason | nothing anyone can open |
| A living row | reason | `REFERENCE_COMMIT` in `crates/vibe-core/src/parity.rs` |
| A symbol cited in the wrong file | reason | `REFERENCE_COMMIT` and `extract_summary` in `crates/vibe-core/src/parity.rs` |
| A symbol in a cited directory | reason | `extract_summary` in `crates/vibe-core/src/compaction/` |
"
    );
    let rows = ledger_rows(&document);
    assert_eq!(rows.len(), 6);
    let findings = resolve(&rows, &root, &vocabulary);
    assert_eq!(
        findings
            .unresolved
            .iter()
            .map(|line| line.split(':').next().unwrap_or_default())
            .collect::<Vec<_>>(),
        [
            "A deleted file",
            "A deleted symbol",
            "A symbol cited in the wrong file"
        ]
    );
    assert!(
        findings.unresolved[2].contains("`extract_summary` is cited in"),
        "only the misplaced symbol of the list is reported: {:?}",
        findings.unresolved
    );
    assert_eq!(findings.unevidenced, ["A row with no artifact".to_owned()]);
}

#[test]
fn a_placement_binds_the_list_right_before_in_and_a_path() {
    let cell = "`A::one` and `two` in `crates/x.rs`, asserted by `three` and by `four` in \
                `crates/y.rs:12`, `five` beside it, the `six` entries in `SEVEN` in \
                `scripts/z.py`, `crates/w.rs` with `eight`, `vibe/core/x.py` in `crates/v.rs`";
    assert_eq!(
        placements(cell),
        [
            ("A::one", "crates/x.rs"),
            ("two", "crates/x.rs"),
            ("four", "crates/y.rs"),
            ("SEVEN", "scripts/z.py"),
        ]
        .map(|(symbol, path)| (symbol.to_owned(), path.to_owned()))
    );
}
