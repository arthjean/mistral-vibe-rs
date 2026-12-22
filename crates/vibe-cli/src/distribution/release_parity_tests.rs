use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::tui::updates::whats_new_content;

const VERSION_CARRIERS: [&str; 4] = [
    "action.yml",
    "scripts/install.sh",
    "scripts/install.ps1",
    "crates/vibe-cli/whats_new.md",
];

const VERSION_FREE_SOURCES: [&str; 3] = [
    "scripts/ci/package-release.sh",
    INSTALLER_VERIFICATION,
    PROGRAMMATIC_SMOKE,
];

const INSTALLERS: [&str; 2] = ["scripts/install.sh", "scripts/install.ps1"];

const INSTALLER_VERIFICATION: &str = "scripts/ci/verify-install-ps1.ps1";

const PROGRAMMATIC_SMOKE: &str = "scripts/ci/smoke-programmatic.py";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{relative} is readable: {error}"))
}

fn workspace_package(key: &str) -> String {
    let manifest: toml::Table =
        toml::from_str(&read("Cargo.toml")).expect("the root manifest is valid TOML");
    manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get(key))
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("[workspace.package] declares {key}"))
        .to_owned()
}

fn version_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in line.chars().chain(std::iter::once(' ')) {
        if character.is_ascii_digit() || character == '.' {
            current.push(character);
            continue;
        }
        let candidate = current.trim_matches('.').to_owned();
        current.clear();
        let parts: Vec<&str> = candidate.split('.').collect();
        let numeric = parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|value| value.is_ascii_digit()));
        if parts.len() == 3 && numeric {
            tokens.push(candidate);
        }
    }
    tokens
}

fn github_slugs(text: &str) -> BTreeSet<String> {
    const PREFIX: &str = "https://github.com/";
    let mut slugs = BTreeSet::new();
    let mut rest = text;
    while let Some(position) = rest.find(PREFIX) {
        rest = &rest[position + PREFIX.len()..];
        let path: String = rest
            .chars()
            .take_while(|value| {
                value.is_ascii_alphanumeric() || matches!(value, '-' | '_' | '.' | '/')
            })
            .collect();
        let segments: Vec<&str> = path.split('/').collect();
        if segments.len() >= 2 && !segments[0].is_empty() && !segments[1].is_empty() {
            slugs.insert(format!("{}/{}", segments[0], segments[1]));
        }
    }
    slugs
}

#[test]
fn every_hand_written_version_matches_the_workspace_manifest() {
    let declared = workspace_package("version");
    let mut offenses = Vec::new();
    for carrier in VERSION_CARRIERS {
        let contents = read(carrier);
        let mut carried = 0_usize;
        for (index, line) in contents.lines().enumerate() {
            for token in version_tokens(line) {
                carried += 1;
                if token != declared {
                    offenses.push(format!(
                        "{carrier}:{} carries {token}, but [workspace.package] version is \
                         {declared}",
                        index + 1
                    ));
                }
            }
        }
        assert!(
            carried > 0,
            "{carrier} no longer carries a version at all, so this scan would pass without \
             measuring anything; restore the literal or drop the file from VERSION_CARRIERS"
        );
    }
    assert!(
        offenses.is_empty(),
        "a version literal drifted from [workspace.package] version: {}",
        offenses.join("; ")
    );
}

#[test]
fn no_release_script_hides_another_version_literal() {
    let mut offenses = Vec::new();
    for source in VERSION_FREE_SOURCES {
        let contents = read(source);
        for (index, line) in contents.lines().enumerate() {
            for token in version_tokens(line) {
                offenses.push(format!("{source}:{} carries {token}", index + 1));
            }
        }
    }
    assert!(
        offenses.is_empty(),
        "release machinery must resolve the version from the manifest rather than repeat it: {}",
        offenses.join("; ")
    );
}

#[test]
fn the_binary_reports_the_version_the_manifest_declares() {
    assert_eq!(
        env!("CARGO_PKG_VERSION"),
        workspace_package("version"),
        "`vibe --version` prints CARGO_PKG_VERSION, which the crate inherits from the workspace"
    );
}

#[test]
fn the_release_notes_heading_names_the_workspace_version() {
    let content = whats_new_content().expect("release notes ship with the binary");
    let heading = content
        .lines()
        .next()
        .expect("the notes open with a heading");
    assert!(
        heading.starts_with("# What's new in v"),
        "the release notes heading changed shape: {heading}"
    );
    assert_eq!(
        heading,
        format!("# What's new in v{}", workspace_package("version")),
        "the release notes name a version the workspace does not declare"
    );
}

#[test]
fn both_installers_fetch_from_the_declared_repository() {
    let repository = workspace_package("repository");
    let mut offenses = Vec::new();
    for installer in INSTALLERS {
        let contents = read(installer);
        let bases: Vec<(usize, &str)> = contents
            .lines()
            .enumerate()
            .filter(|(_, line)| line.contains("releases/download"))
            .map(|(index, line)| (index + 1, line))
            .collect();
        assert_eq!(
            bases.len(),
            1,
            "{installer} must compute exactly one release base, found {}",
            bases.len()
        );
        let (number, line) = bases[0];
        if !line.contains(&format!("{repository}/releases/download/v")) {
            offenses.push(format!(
                "{installer}:{number} resolves {}, but [workspace.package] repository is \
                 {repository}",
                line.trim()
            ));
        }
        for slug in github_slugs(&contents) {
            if !repository.ends_with(&slug) {
                offenses.push(format!(
                    "{installer} names github.com/{slug}, but [workspace.package] repository is \
                     {repository}"
                ));
            }
        }
    }
    assert!(
        offenses.is_empty(),
        "an installer fetches from a repository the manifest does not declare: {}",
        offenses.join("; ")
    );
}

#[test]
fn the_upgrade_commands_rerun_an_installer_this_repository_publishes() {
    let repository = workspace_package("repository");
    let commands = crate::distribution::upgrade_commands();
    assert_eq!(
        commands.len(),
        1,
        "one installer is published per platform, found {commands:?}"
    );
    let command = &commands[0];
    let script = if cfg!(windows) {
        "install.ps1"
    } else {
        "install.sh"
    };
    let slug = repository
        .strip_prefix("https://github.com/")
        .expect("the declared repository is a GitHub URL");
    assert!(
        command.contains(&format!(
            "https://raw.githubusercontent.com/{slug}/main/scripts/{script}"
        )),
        "the upgrade command does not fetch the declared repository's {script}: {command}"
    );
    assert!(
        repo_root().join("scripts").join(script).is_file(),
        "the upgrade command fetches scripts/{script}, which this repository does not publish"
    );
}

#[test]
fn the_installer_verification_refuses_on_the_words_the_installer_throws() {
    let verification = read(INSTALLER_VERIFICATION);
    let installer = read("scripts/install.ps1");

    let mut patterns = Vec::new();
    let mut rest = verification.as_str();
    const PREFIX: &str = "-Pattern \"";
    while let Some(position) = rest.find(PREFIX) {
        rest = &rest[position + PREFIX.len()..];
        let (pattern, tail) = rest
            .split_once('"')
            .unwrap_or_else(|| panic!("{INSTALLER_VERIFICATION} closes every -Pattern literal"));
        patterns.push(pattern.to_owned());
        rest = tail;
    }
    assert!(
        patterns.len() >= 2,
        "{INSTALLER_VERIFICATION} asserts {} refusals; the story names two, the interrupted \
         upgrade and the mismatched digest",
        patterns.len()
    );
    for pattern in &patterns {
        assert!(
            installer
                .lines()
                .any(|line| line.contains("throw") && line.contains(pattern.as_str())),
            "{INSTALLER_VERIFICATION} expects a refusal matching `{pattern}`, which no \
             scripts/install.ps1 throw emits"
        );
    }

    let required = [
        (
            "file://",
            "the verification must install from the local release the job just packaged",
        ),
        (
            "-Uninstall",
            "the verification must exercise removal as well as installation",
        ),
        (
            "--version",
            "the verification must run the installed binary",
        ),
        (
            "VIBE_USER_ENVIRONMENT_KEY",
            "the verification must hand the installer a scratch user PATH, never the real one",
        ),
        (
            "Invoke-FreshShell",
            "the verification must resolve vibe the way a new shell does, from the user PATH",
        ),
        (
            "Get-InstallEntryCount",
            "the verification must assert that a reinstall leaves the PATH entry single",
        ),
        (
            "SetEnvironmentVariable('Path'",
            "the verification must assert the manual command an unwritable PATH prints",
        ),
    ];
    for (needle, why) in required {
        assert!(
            verification.contains(needle),
            "{INSTALLER_VERIFICATION} is missing `{needle}`: {why}"
        );
    }
    assert!(
        installer.contains("$env:VIBE_USER_ENVIRONMENT_KEY"),
        "scripts/install.ps1 must read the user PATH key the verification points at a scratch key"
    );
}

const PUBLISHED_BINARIES: [&str; 2] = ["vibe", "vibe-acp"];

const UNPUBLISHED_REFERENCE_BINARY: &str = "vibe-app-server";

fn packaged_binaries() -> BTreeSet<String> {
    let script = read("scripts/ci/package-release.sh");
    script
        .lines()
        .filter_map(|line| {
            let staged = line
                .trim()
                .strip_prefix("cp \"${binary_directory}/")?
                .split("${binary_suffix}\"")
                .next()?;
            (!staged.is_empty()).then(|| staged.to_owned())
        })
        .collect()
}

fn published_bin_targets() -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    let crates = repo_root().join("crates");
    let entries = fs::read_dir(&crates).expect("the workspace holds a crates directory");
    for entry in entries {
        let manifest_path = entry
            .expect("a crates entry is readable")
            .path()
            .join("Cargo.toml");
        let Ok(text) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let manifest: toml::Table = toml::from_str(&text)
            .unwrap_or_else(|error| panic!("{} is valid TOML: {error}", manifest_path.display()));
        let Some(bins) = manifest.get("bin").and_then(toml::Value::as_array) else {
            continue;
        };
        for bin in bins {
            if bin.get("required-features").is_some() {
                continue;
            }
            let name = bin
                .get("name")
                .and_then(toml::Value::as_str)
                .unwrap_or_else(|| {
                    panic!(
                        "{} declares a [[bin]] with no name",
                        manifest_path.display()
                    )
                });
            targets.insert(name.to_owned());
        }
    }
    targets
}

#[test]
fn the_release_publishes_exactly_the_two_binaries_the_ledger_records() {
    let expected: BTreeSet<String> = PUBLISHED_BINARIES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();

    assert_eq!(
        packaged_binaries(),
        expected,
        "scripts/ci/package-release.sh packages a binary set the accepted-divergence table does \
         not describe; move the ledger entry in docs/parity.md in the same change"
    );
    assert_eq!(
        published_bin_targets(),
        expected,
        "the workspace declares a publishable [[bin]] the accepted-divergence table does not \
         describe; move the ledger entry in docs/parity.md in the same change"
    );

    for installer in INSTALLERS {
        let text = read(installer);
        for binary in PUBLISHED_BINARIES {
            assert!(
                text.contains(binary),
                "{installer} installs no {binary}, so the archive carries a binary no user receives"
            );
        }
        assert!(
            !text.contains(UNPUBLISHED_REFERENCE_BINARY),
            "{installer} names {UNPUBLISHED_REFERENCE_BINARY}, which closes the divergence \
             docs/parity.md records as accepted"
        );
    }
}
