#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the figures are test machinery: a check that fails is the calling test failing"
)]

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Value, json};

use super::manifest;
use super::replay::repository;

pub const SCORECARD: &str = "docs/parity.md";

pub const FIGURES_SECTION: &str = "## Measured figures";

pub const ACCEPTED_SECTION: &str = "## Accepted divergences";

pub const RECORD: &str = "figures.jsonl";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Figures {
    pub conformant: usize,
    pub accepted: usize,
    pub total: usize,
    pub accepted_differences: usize,
    pub gap_differences: usize,
    pub prose_differences: usize,
}

impl Figures {
    #[must_use]
    pub fn decided(conformant: usize, total: usize, accepted_differences: usize) -> Self {
        Self {
            conformant,
            accepted: total.saturating_sub(conformant),
            total,
            accepted_differences,
            gap_differences: 0,
            prose_differences: 0,
        }
    }

    #[must_use]
    pub fn parity(self) -> usize {
        percent(self.conformant + self.accepted, self.total)
    }

    #[must_use]
    pub fn conformance(self) -> usize {
        percent(self.conformant, self.total)
    }

    fn add(self, other: Self) -> Self {
        Self {
            conformant: self.conformant + other.conformant,
            accepted: self.accepted + other.accepted,
            total: self.total + other.total,
            accepted_differences: self.accepted_differences + other.accepted_differences,
            gap_differences: self.gap_differences + other.gap_differences,
            prose_differences: self.prose_differences + other.prose_differences,
        }
    }
}

#[must_use]
pub fn percent(part: usize, whole: usize) -> usize {
    (part * 100).checked_div(whole).unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub heading: String,
    pub platform: String,
    pub row: String,
    pub commit: String,
    pub figures: Figures,
}

impl fmt::Display for Line {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let figures = self.figures;
        write!(
            formatter,
            "| `{}` | {} | {} | `{}` | {} | {} | {} | {} | {} | {} |",
            self.heading,
            self.platform,
            self.row,
            self.commit,
            figures.conformant,
            figures.accepted,
            figures.total,
            figures.accepted_differences,
            figures.gap_differences,
            figures.prose_differences
        )
    }
}

#[must_use]
pub fn lines(document: &str) -> Vec<Line> {
    section(document, FIGURES_SECTION)
        .filter(|line| line.starts_with("| `"))
        .map(|line| parse(line).unwrap_or_else(|| panic!("{SCORECARD}: unreadable line `{line}`")))
        .collect()
}

fn parse(line: &str) -> Option<Line> {
    let cells: Vec<&str> = line
        .trim()
        .strip_prefix('|')?
        .strip_suffix('|')?
        .split('|')
        .map(str::trim)
        .collect();
    let [heading, platform, row, commit, numbers @ ..] = cells.as_slice() else {
        return None;
    };
    let unquote = |cell: &str| -> Option<String> {
        Some(cell.strip_prefix('`')?.strip_suffix('`')?.to_owned())
    };
    let numbers: Vec<usize> = numbers
        .iter()
        .map(|cell| cell.parse().ok())
        .collect::<Option<_>>()?;
    let [
        conformant,
        accepted,
        total,
        accepted_differences,
        gap_differences,
        prose_differences,
    ] = numbers.as_slice()
    else {
        return None;
    };
    Some(Line {
        heading: unquote(heading)?,
        platform: (*platform).to_owned(),
        row: (*row).to_owned(),
        commit: unquote(commit)?,
        figures: Figures {
            conformant: *conformant,
            accepted: *accepted,
            total: *total,
            accepted_differences: *accepted_differences,
            gap_differences: *gap_differences,
            prose_differences: *prose_differences,
        },
    })
}

pub fn section<'d>(document: &'d str, title: &'d str) -> impl Iterator<Item = &'d str> {
    document
        .lines()
        .skip_while(move |line| line.trim() != title)
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
}

#[must_use]
pub fn accepted_divergences(document: &str) -> BTreeSet<&str> {
    section(document, ACCEPTED_SECTION)
        .filter_map(|line| line.strip_prefix("| "))
        .filter_map(|line| line.split_once(" |"))
        .map(|(name, _)| name.trim())
        .filter(|name| !name.is_empty() && !name.starts_with("---") && *name != "Part")
        .collect()
}

pub const ALL: &str = "all";

#[must_use]
pub fn holds_on(line: &Line, host: &str) -> bool {
    line.platform == ALL || line.platform == host
}

#[must_use]
pub fn by_row(lines: &[Line]) -> std::collections::BTreeMap<String, Figures> {
    let mut rows = std::collections::BTreeMap::new();
    for line in lines.iter().filter(|line| holds_on(line, "linux")) {
        let entry: &mut Figures = rows.entry(line.row.clone()).or_default();
        *entry = entry.add(line.figures);
    }
    rows
}

#[must_use]
pub fn scorecard() -> String {
    std::fs::read_to_string(repository().join(SCORECARD)).expect("the scorecard is committed")
}

#[must_use]
pub fn abbreviate(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

#[must_use]
pub fn record(heading: &str, corpus: &str, figures: Figures, detail: Value) -> Line {
    let manifest = manifest::load();
    let listing = manifest
        .entry(corpus)
        .unwrap_or_else(|| panic!("{corpus} is not listed in {}", manifest::MANIFEST));
    let commit = listing
        .commit
        .as_deref()
        .unwrap_or_else(|| panic!("{} records no commit for {corpus}", manifest::MANIFEST));
    let measured = Line {
        heading: heading.to_owned(),
        platform: std::env::consts::OS.to_owned(),
        row: listing.row.clone(),
        commit: abbreviate(commit).to_owned(),
        figures,
    };
    super::live::record(
        RECORD,
        &json!({
            "heading": heading,
            "platform": measured.platform,
            "corpus": corpus,
            "row": measured.row,
            "commit": measured.commit,
            "line": measured.to_string(),
            "figures": {
                "conformant": figures.conformant,
                "accepted": figures.accepted,
                "total": figures.total,
                "acceptedDifferences": figures.accepted_differences,
                "gapDifferences": figures.gap_differences,
                "proseDifferences": figures.prose_differences,
            },
            "detail": detail,
            "test": super::live::test_name(),
        }),
    );
    measured
}

pub fn check(measured: &Line) {
    if super::debt::measuring() {
        return;
    }
    let heading = &measured.heading;
    let host = &measured.platform;
    let document = scorecard();
    let declared: Vec<Line> = lines(&document)
        .into_iter()
        .filter(|line| line.heading == *heading && holds_on(line, host))
        .collect();
    let mut expected = measured.clone();
    match declared.as_slice() {
        [] => {
            expected.platform = ALL.to_owned();
            panic!(
                "{SCORECARD} declares no figures for `{heading}` on {host}; add this line to its \
                 \"{FIGURES_SECTION}\" table (marked `{host}` instead of `{ALL}` when another \
                 platform counts otherwise):\n{expected}"
            );
        }
        [line] => {
            expected.platform.clone_from(&line.platform);
            assert!(
                *line == expected,
                "the figures of `{heading}` moved on {host}; update its line of {SCORECARD} \
                 \"{FIGURES_SECTION}\" (and the row it measures) to what this run counted:\n  \
                 declared: {line}\n  measured: {expected}"
            );
        }
        _ => panic!("{SCORECARD} declares the figures of `{heading}` more than once on {host}"),
    }
}

pub fn assert_figures(heading: &str, corpus: &str, figures: Figures, detail: Value) {
    check(&record(heading, corpus, figures, detail));
}
