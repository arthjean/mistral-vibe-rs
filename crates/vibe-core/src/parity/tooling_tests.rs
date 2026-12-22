use std::fs;

use super::replay::repository;

const NEXTEST: &str = ".config/nextest.toml";

const PARITY_FILTER: &str =
    "test(/parity|pinned_reference|each_other_s_secrets/) | binary(/parity/)";

const PROBES_OUTSIDE_PARITY_PATHS: [(&str, &str); 3] = [
    ("crates/vibe-cli/tests/e2e/reference.rs", "binary(e2e)"),
    (
        "crates/vibe-cli/tests/support/telemetry_session.rs",
        "binary(/parity/)",
    ),
    (
        "crates/vibe-core/src/auth/keyring/win_vault/win_vault_tests.rs",
        "each_other_s_secrets",
    ),
];

fn read(path: &str) -> String {
    fs::read_to_string(repository().join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn pinned_version<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = text.split_once(prefix)?.1;
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    Some(&rest[..end]).filter(|version| !version.is_empty())
}

#[test]
fn the_parity_scripts_are_linted_and_type_checked_at_one_version_of_each_tool() {
    let agents = read("AGENTS.md");
    let config = read("scripts/parity/pyproject.toml");
    let requirements = format!("\n{}", read("scripts/parity/lint-requirements.txt"));
    let ruff = pinned_version(&requirements, "\nruff==").expect("a pinned ruff");
    let mypy = pinned_version(&requirements, "\nmypy==").expect("a pinned mypy");
    assert!(
        config.contains(&format!("required-version = \"=={ruff}\"")),
        "scripts/parity/pyproject.toml requires a ruff other than the {ruff} the requirements pin"
    );
    assert!(
        agents.contains(&format!("uvx ruff@{ruff} check . && uvx mypy=={mypy}")),
        "AGENTS.md runs other versions than the ruff {ruff} and mypy {mypy} the requirements pin"
    );
}

#[test]
fn no_nextest_profile_retries_a_parity_test_and_the_full_report_lists_skips() {
    let config: toml::Table =
        toml::from_str(&read(NEXTEST)).expect("the nextest configuration parses");
    let profiles = config["profile"].as_table().expect("nextest profiles");
    for (name, profile) in profiles {
        let retries = profile
            .get("retries")
            .and_then(toml::Value::as_integer)
            .unwrap_or(0);
        if retries == 0 {
            continue;
        }
        let overridden = profile
            .get("overrides")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .any(|entry| {
                entry["filter"].as_str() == Some(PARITY_FILTER)
                    && entry.get("retries").and_then(toml::Value::as_integer) == Some(0)
            });
        assert!(
            overridden,
            "profile {name} retries tests and does not exempt parity: a retry hides what the \
             first run measured"
        );
    }
    let junit = &profiles["full"]["junit"];
    assert_eq!(junit["path"].as_str(), Some("junit.xml"));
    assert_eq!(junit["report-skipped"].as_str(), Some("ignored"));
    assert_eq!(
        profiles["parity-live"]["retries"].as_integer(),
        Some(0),
        "the live profile never retries"
    );
}

#[test]
fn the_full_and_live_profiles_run_the_tests_the_default_leaves_out() {
    let config: toml::Table =
        toml::from_str(&read(NEXTEST)).expect("the nextest configuration parses");
    for name in ["full", "parity-live"] {
        assert_eq!(
            config["profile"][name]
                .get("default-filter")
                .and_then(toml::Value::as_str),
            Some("all()"),
            "{NEXTEST}: profile {name} inherits the filter that skips the slow tests, \
             so no run would execute them"
        );
    }
}

fn rust_sources(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn every_live_probe_outside_a_parity_path_is_exempt_from_retries() {
    let root = repository();
    let mut sources = Vec::new();
    rust_sources(&root.join("crates"), &mut sources);
    let mut callers: Vec<String> = sources
        .iter()
        .filter_map(|path| {
            let relative = path
                .strip_prefix(&root)
                .ok()?
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let text = fs::read_to_string(path).ok()?;
            let probes = [
                "pinned_reference(",
                "pinned_reference_native(",
                ".probe(",
                "pinned_environment(",
            ]
            .iter()
            .any(|call| text.contains(call));
            (probes && !relative.contains("parity")).then_some(relative)
        })
        .collect();
    callers.sort();
    let mut listed: Vec<String> = PROBES_OUTSIDE_PARITY_PATHS
        .iter()
        .map(|(path, _)| (*path).to_owned())
        .collect();
    listed.sort();
    assert_eq!(
        callers, listed,
        "a live probe outside a parity-named path is retried by the `full` profile unless \
         {NEXTEST} exempts it: add its test name to the filter `{PARITY_FILTER}` and list it here"
    );
    let filter = read(NEXTEST);
    for (path, term) in PROBES_OUTSIDE_PARITY_PATHS {
        assert!(
            PARITY_FILTER.contains(term) || filter.contains(&format!("filter = \"{term}\"")),
            "{path}: `{term}` exempts none of its probes from retries"
        );
        if !term.contains('(') {
            let text = read(path);
            assert!(
                text.lines()
                    .any(|line| line.starts_with("fn ") && line.contains(term)),
                "{path}: no test function is named after `{term}`, so the filter misses it"
            );
        }
    }
}

const CAUSE_TAG: &str = r#""windows: [^"]*\(US-[0-9]+(, US-[0-9]+)*\)""#;
const BY_DESIGN: &str = r#""windows by design: "#;

fn literal_at(text: &str, start: usize) -> &str {
    let mut escaped = false;
    for (offset, character) in text[start + 1..].char_indices() {
        match character {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return &text[start..start + 1 + offset + 1],
            _ => escaped = false,
        }
    }
    &text[start..]
}

#[test]
fn every_windows_ignore_reason_names_its_cause_and_its_story_or_that_it_is_by_design() {
    use regex::Regex;

    let caused = Regex::new(CAUSE_TAG).expect("the cause pattern compiles");
    let attribute = Regex::new(
        r#"cfg_attr\(\s*(?:windows|not\(unix\)|target_os\s*=\s*"windows")\s*,\s*ignore\b\s*(=\s*)?"#,
    )
    .expect("the attribute pattern compiles");
    let root = repository();
    let mut sources = Vec::new();
    rust_sources(&root.join("crates"), &mut sources);
    let mut offenders = Vec::new();
    let mut tags = 0;
    for path in &sources {
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if relative == "crates/vibe-core/src/parity/tooling_tests.rs" {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let line_of = |offset: usize| text[..offset].matches('\n').count() + 1;
        for (start, _) in text.match_indices("\"windows: ") {
            let reason = literal_at(&text, start);
            tags += 1;
            if reason.contains('\n') || !caused.is_match(reason) {
                offenders.push(format!("{relative}:{}: {reason}", line_of(start)));
            }
        }
        for found in attribute.captures_iter(&text) {
            let whole = found.get(0).expect("a match");
            let rest = &text[whole.end()..];
            if rest.starts_with("\\\"") {
                continue;
            }
            let reasoned = found.get(1).is_some()
                && rest.starts_with('"')
                && (rest.starts_with(BY_DESIGN) || rest.starts_with("\"windows: "));
            if !reasoned {
                let shown: String = rest.chars().take(60).collect();
                offenders.push(format!(
                    "{relative}:{}: an ignore reason that is not a tag literal: {shown}",
                    line_of(whole.start())
                ));
            }
        }
    }
    assert!(
        tags > 0,
        "no `windows:` tag found, so the scan reads nothing"
    );
    assert!(
        offenders.is_empty(),
        "these Windows ignore reasons name no cause; write each as one literal \
         `\"windows: <cause> (US-NNN)\"` or `\"windows by design: <cause>\"` \
         (AGENTS.md, Quality gates):\n{}",
        offenders.join("\n")
    );
}
