#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "an integration failure must terminate with the output the launch produced"
)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

mod support;
use support::FixtureEnvironment;

#[test]
fn a_parse_failure_exits_two_under_a_usage_block_on_standard_error() {
    let cases: &[(&[&str], &str)] = &[
        (&["--bogus"], "vibe: error: unrecognized arguments: --bogus"),
        (
            &["--output", "bogus"],
            "vibe: error: argument --output: invalid choice: 'bogus' (choose from text, json, \
             streaming)",
        ),
        (
            &["--agent"],
            "vibe: error: argument --agent: expected one argument",
        ),
        (
            &["--max-turns", "x"],
            "vibe: error: argument --max-turns: invalid int value: 'x'",
        ),
        (
            &["-c", "--resume"],
            "vibe: error: argument --resume: not allowed with argument -c/--continue",
        ),
    ];
    for (argv, expected) in cases {
        let output = launch(argv);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(2), "{argv:?} stderr: {stderr}");
        assert!(stdout.is_empty(), "{argv:?} wrote to stdout: {stdout}");
        assert!(
            stderr.starts_with("usage: vibe "),
            "{argv:?} opened without a usage block: {stderr}"
        );
        assert_eq!(
            stderr.lines().next_back(),
            Some(*expected),
            "{argv:?} stderr: {stderr}"
        );
    }
}

#[test]
fn a_missing_programmatic_prompt_exits_one_under_the_reference_prefix() {
    let output = launch_with_key(&["--prompt", ""]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(stdout.is_empty(), "the refusal reached stdout: {stdout}");
    assert_eq!(
        stderr.lines().next_back(),
        Some("Error: No prompt provided for programmatic mode"),
        "stderr: {stderr}"
    );
    assert!(
        !stderr.contains("invalid arguments"),
        "this port's own error-kind name reached the user: {stderr}"
    );
}

#[test]
fn the_help_and_the_version_exit_zero_on_standard_output() {
    for argv in [
        ["-h"].as_slice(),
        ["--help"].as_slice(),
        ["-v"].as_slice(),
        ["--version"].as_slice(),
    ] {
        let output = launch(argv);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(0), "{argv:?} stderr: {stderr}");
        assert!(!stdout.is_empty(), "{argv:?} printed nothing");
        assert!(stderr.is_empty(), "{argv:?} wrote to stderr: {stderr}");
    }
}

#[test]
fn a_budget_already_spent_stops_the_run_before_its_first_request() {
    for (budget, answer) in [
        (["--max-turns", "-5"], "Turn limit of -5 reached"),
        (["--max-turns", "0"], "Turn limit of 0 reached"),
        (["--max-tokens", "-1"], "Token limit exceeded: 0 > -1"),
        (
            ["--max-price", "-2.5"],
            "Price limit exceeded: $0.0000 > $-2.50",
        ),
    ] {
        let mut argv = vec![
            "-p",
            "hello",
            "--trust",
            "--api-base",
            "http://127.0.0.1:9/v1",
            "--legacy-harness",
        ];
        argv.extend(budget);
        let output = launch_with_key(&argv);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{budget:?} stderr: {stderr}");
        assert_eq!(
            stderr.lines().next_back(),
            Some(format!("<vibe_stop_event>{answer}</vibe_stop_event>").as_str()),
            "{budget:?} stderr: {stderr}"
        );
    }
}

#[test]
fn a_negative_turn_budget_is_refused_by_the_unified_session() {
    for flags in [
        [].as_slice(),
        ["--smart-approve"].as_slice(),
        ["--experimental-harness"].as_slice(),
    ] {
        let mut argv = vec![
            "-p",
            "hello",
            "--trust",
            "--api-base",
            "http://127.0.0.1:9/v1",
            "--max-turns",
            "-5",
        ];
        argv.extend(flags);
        let output = launch_with_key(&argv);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{flags:?} stderr: {stderr}");
        assert_eq!(
            stderr.lines().next_back(),
            Some("Error: Invalid request parameters"),
            "{flags:?} stderr: {stderr}"
        );
    }
}

#[test]
fn the_legacy_harness_flag_starts_a_legacy_programmatic_run() {
    for flags in [
        ["--legacy-harness"].as_slice(),
        ["--smart-approve", "--legacy-harness"].as_slice(),
    ] {
        let mut argv = vec![
            "-p",
            "hello",
            "--trust",
            "--api-base",
            "http://127.0.0.1:9/v1",
            "--max-turns",
            "0",
        ];
        argv.extend(flags);
        let output = launch_with_key(&argv);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{flags:?} stderr: {stderr}");
        assert_eq!(
            stderr.lines().next_back(),
            Some("<vibe_stop_event>Turn limit of 0 reached</vibe_stop_event>"),
            "{flags:?} stderr: {stderr}"
        );
    }
}

fn launch(argv: &[&str]) -> Output {
    launch_in(argv, None)
}

fn launch_with_key(argv: &[&str]) -> Output {
    launch_in(argv, Some("fixture"))
}

fn launch_in(argv: &[&str], credential: Option<&str>) -> Output {
    let root = tempfile::tempdir().expect("fixture root");
    let home = root.path().join("home");
    fs::create_dir_all(&home).expect("home directory");
    let mut command = Command::new(env!("CARGO_BIN_EXE_vibe"));
    command
        .env_clear_keeping_base()
        .env_home(&home)
        .env("VIBE_HOME", home.join(".vibe"))
        .env("TERM", "dumb")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
    if let Some(credential) = credential {
        command.env("MISTRAL_API_KEY", credential);
    }
    command
        .current_dir(canonical(root.path()))
        .args(argv)
        .stdin(Stdio::null())
        .output()
        .expect("vibe launched")
}

fn canonical(path: &Path) -> std::path::PathBuf {
    vibe_core::platform::canonicalize(path).expect("the fixture path resolves")
}
