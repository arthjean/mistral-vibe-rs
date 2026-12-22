#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "an integration failure must terminate with the output the launch produced"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use vibe_core::parity::debt::{Debt, Note, assert_notes};

mod support;
use support::{FixtureEnvironment, canonical};

#[test]
fn a_missing_workdir_is_reported_resolved() {
    let root = tempfile::tempdir().expect("fixture root");
    let workspace = canonical(root.path());
    let output = launch(root.path(), &workspace, &["--workdir", "there/../missing"]);

    let stdout = report(&output);
    let expected = workspace.join("missing");
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
    assert!(
        stdout.contains(&format!(
            "Error: --workdir names no existing directory: {}",
            expected.display()
        )),
        "the resolved path must be named, stdout: {stdout}"
    );
    assert_no_operating_system_error(&output);
}

#[test]
fn a_tilde_workdir_expands_before_the_existence_check() {
    let root = tempfile::tempdir().expect("fixture root");
    let output = launch(root.path(), root.path(), &["--workdir", "~/missing"]);

    let stdout = report(&output);
    let home = root.path().join("home");
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
    assert!(
        stdout.contains(&home.join("missing").display().to_string()),
        "the tilde must expand to the home, stdout: {stdout}"
    );
    assert!(
        !stdout.contains("~/missing"),
        "the unexpanded spelling must not be reported, stdout: {stdout}"
    );
}

#[test]
fn a_missing_add_dir_is_reported_as_it_was_typed() {
    let root = tempfile::tempdir().expect("fixture root");
    let workspace = canonical(root.path());
    let output = launch(root.path(), &workspace, &["--add-dir", "./missing"]);

    let stdout = report(&output);
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
    assert!(
        stdout.contains("Error: --add-dir path names no existing directory: ./missing"),
        "the typed argument must be named, stdout: {stdout}"
    );
    assert!(
        !stdout.contains(&workspace.join("missing").display().to_string()),
        "the resolved path must not be reported, stdout: {stdout}"
    );
    assert_no_operating_system_error(&output);
}

#[test]
fn the_first_bad_add_dir_is_the_one_reported() {
    let root = tempfile::tempdir().expect("fixture root");
    let workspace = canonical(root.path());
    fs::create_dir_all(workspace.join("present")).expect("present directory");
    let output = launch(
        root.path(),
        &workspace,
        &["--add-dir", "present", "--add-dir", "second-missing"],
    );

    let stdout = report(&output);
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
    assert!(
        stdout.contains("Error: --add-dir path names no existing directory: second-missing"),
        "the second value must be the one named, stdout: {stdout}"
    );
    assert!(
        !stdout.contains("present"),
        "the value that resolved must not be named, stdout: {stdout}"
    );
}

#[test]
fn a_deleted_working_directory_explains_itself_and_offers_workdir() {
    if !Path::new("/bin/sh").exists() {
        eprintln!("skipping: no POSIX shell to leave a process in a deleted directory");
        return;
    }
    let root = tempfile::tempdir().expect("fixture root");
    let home = root.path().join("home");
    fs::create_dir_all(&home).expect("home directory");
    let gone = canonical(root.path()).join("gone");
    fs::create_dir_all(&gone).expect("doomed directory");

    let output = Command::new("/bin/sh")
        .env_clear_keeping_base()
        .env_home(&home)
        .env("VIBE_HOME", home.join(".vibe"))
        .env("TERM", "dumb")
        .arg("-c")
        .arg(format!(
            "cd '{gone}' && rmdir '{gone}' && exec '{binary}' --prompt hi",
            gone = gone.display(),
            binary = env!("CARGO_BIN_EXE_vibe"),
        ))
        .stdin(Stdio::null())
        .output()
        .expect("the shell launched vibe");

    let stdout = report(&output);
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
    let mut lines = stdout
        .lines()
        .skip_while(|line| !line.starts_with("Error: The current working directory"));
    let first = lines.next().unwrap_or_else(|| {
        panic!("the deletion must be stated first, stdout: {stdout}");
    });
    assert_eq!(
        first, "Error: The current working directory is gone.",
        "stdout: {stdout}"
    );
    let second = lines
        .next()
        .unwrap_or_else(|| panic!("the way out must follow, stdout: {stdout}"));
    assert!(
        second.contains("--workdir"),
        "the second line must offer --workdir, stdout: {stdout}"
    );
    assert_no_operating_system_error(&output);
}

#[test]
fn the_update_routes_refuse_a_bad_directory_before_the_network() {
    let root = tempfile::tempdir().expect("fixture root");
    let workspace = canonical(root.path());
    for argv in [
        &["--check-upgrade", "--workdir", "missing"][..],
        &["update", "--workdir", "missing"][..],
    ] {
        let output = launch(root.path(), &workspace, argv);
        let stdout = report(&output);
        assert_eq!(output.status.code(), Some(1), "{argv:?} stdout: {stdout}");
        assert!(
            stdout.contains("Error: --workdir names no existing directory:"),
            "{argv:?} must refuse the directory, stdout: {stdout}"
        );
        assert!(
            !stdout.contains("Update check failed"),
            "{argv:?} must not reach the release index, stdout: {stdout}"
        );
    }
    let output = launch(
        root.path(),
        &workspace,
        &["update", "--add-dir", "./missing"],
    );
    let stdout = report(&output);
    assert_eq!(output.status.code(), Some(1), "stdout: {stdout}");
    assert!(
        stdout.contains("Error: --add-dir path names no existing directory: ./missing"),
        "stdout: {stdout}"
    );
}

#[test]
fn every_recorded_startup_failure_replays_at_the_process_boundary() {
    let corpus: serde_json::Value =
        serde_json::from_str(include_str!("runtime-parity/cli-surface.json"))
            .expect("the corpus parses");
    let cases: Vec<&serde_json::Value> = corpus["scenarios"]
        .as_array()
        .expect("the corpus lists its scenarios")
        .iter()
        .filter(|case| {
            case["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("case/startup/"))
        })
        .collect();
    assert!(
        cases.len() >= 5,
        "the corpus no longer carries the startup vectors"
    );
    let mut debt = Debt::load(LISTED, HEADING);
    let mut unexplained = Vec::new();
    let mut compared = BTreeSet::new();
    for case in cases {
        let name = case["name"].as_str().expect("a case carries a name");
        let id = name.trim_start_matches("case/startup/");
        let argv: Vec<&str> = case["scenario"]["argv"]
            .as_array()
            .expect("a case carries its argv")
            .iter()
            .map(|word| word.as_str().expect("an argv word is a string"))
            .collect();
        let Some(output) = replay_startup(id, &argv) else {
            eprintln!("skipping {id}: no POSIX shell to leave a process in a deleted directory");
            continue;
        };
        compared.insert(name.to_owned());
        let observed = &case["observed"];
        let port = serde_json::json!({
            "exit": output.status.code(),
            "stdout": !output.stdout.is_empty(),
            "stderr": !output.stderr.is_empty(),
        });
        for key in ["exit", "stdout", "stderr"] {
            if observed[key] != port[key] && !debt.absorb(name, &format!("/{key}")) {
                unexplained.push(format!("{name} /{key}"));
            }
        }
    }
    assert!(
        unexplained.is_empty(),
        "the startup vectors depart from the corpus where its measured debt does not say they \
         may:\n{}",
        unexplained.join("\n")
    );
    debt.retain_compared(|scenario| compared.contains(scenario));
    debt.assert_settled();
}

const LISTED: &str = "crates/vibe-cli/tests/runtime-parity/cli-surface.json";

const HEADING: &str = "cli surface parity (startup failures at the process boundary):";

const DEBT_NOTES: &[Note] = &[
    Note {
        scenarios: &[
            "case/startup/add-dir-missing",
            "case/startup/add-dir-second-missing",
            "case/startup/check-upgrade-workdir-missing",
            "case/startup/workdir-missing",
            "case/startup/working-directory-deleted",
        ],
        pointers: &["/stderr", "/stdout"],
        reason: "the v3.1.0 launcher reports a refused directory on stderr; this port reports it \
                 on stdout",
    },
    Note {
        scenarios: &["case/startup/update-add-dir-missing"],
        pointers: &["/exit"],
        reason: "the v3.1.0 `update` subcommand exits 0 without checking `--add-dir`; this port \
                 validates it and exits 1",
    },
];

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(LISTED, DEBT_NOTES);
}

fn replay_startup(case: &str, argv: &[&str]) -> Option<Output> {
    let root = tempfile::tempdir().expect("fixture root");
    let home = root.path().join("home");
    fs::create_dir_all(&home).expect("home directory");
    let workspace = canonical(root.path()).join("workspace");
    fs::create_dir_all(&workspace).expect("workspace directory");
    let mut command = if case == "working-directory-deleted" {
        if !Path::new("/bin/sh").exists() {
            return None;
        }
        let words = argv
            .iter()
            .map(|word| format!(" '{word}'"))
            .collect::<String>();
        let mut shell = Command::new("/bin/sh");
        shell.arg("-c").arg(format!(
            "cd '{workspace}' && rmdir '{workspace}' && exec '{binary}'{words}",
            workspace = workspace.display(),
            binary = env!("CARGO_BIN_EXE_vibe"),
        ));
        shell
    } else {
        fs::create_dir_all(workspace.join("present")).expect("the present directory");
        let mut launch = Command::new(env!("CARGO_BIN_EXE_vibe"));
        launch.current_dir(&workspace).args(argv);
        launch
    };
    Some(
        command
            .env_clear_keeping_base()
            .env_home(&home)
            .env("VIBE_HOME", home.join(".vibe"))
            .env("VIBE_UPDATE_BASE_URL", "http://127.0.0.1:9")
            .env("TERM", "dumb")
            .stdin(Stdio::null())
            .output()
            .expect("vibe launched"),
    )
}

fn report(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !stderr.contains("Error: "),
        "the failure belongs on standard output, stderr: {stderr}"
    );
    stdout
}

fn assert_no_operating_system_error(output: &Output) {
    let both = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !both.contains("os error") && !both.contains("startup I/O failed"),
        "a generic I/O sentence reached the user: {both}"
    );
}

fn launch(home_root: &Path, workspace: &Path, arguments: &[&str]) -> Output {
    let home = home_root.join("home");
    fs::create_dir_all(&home).expect("home directory");
    Command::new(env!("CARGO_BIN_EXE_vibe"))
        .env_clear_keeping_base()
        .env_home(&home)
        .env("VIBE_HOME", home.join(".vibe"))
        .env("VIBE_UPDATE_BASE_URL", "http://127.0.0.1:9")
        .env("TERM", "dumb")
        .current_dir(workspace)
        .args(arguments)
        .args(["--prompt", "hi"])
        .stdin(Stdio::null())
        .output()
        .expect("vibe launched")
}
