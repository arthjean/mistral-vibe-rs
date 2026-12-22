use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use super::replay::repository;

fn check(root: &Path) -> Output {
    Command::new("python3")
        .arg(repository().join("scripts/parity/import_rules.py"))
        .arg(root)
        .env_remove("PYTHONPATH")
        .output()
        .expect("python3 runs the import rules")
}

#[test]
fn no_driver_imports_a_driver_and_every_table_imports_the_standard_library_only() {
    let output = check(&repository());
    assert!(
        output.status.success(),
        "the parity scripts break the import rules of AGENTS.md. A driver is a module the \
         manifest or repin_plan.json names, or one that parses a command line; a `*_cases.py` or \
         `*_scenarios.py` table belongs to the driver it is named after; every other module is \
         shared:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary = String::from_utf8_lossy(&output.stdout);
    let drivers: usize = summary
        .split_whitespace()
        .next()
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("an unexpected summary: {summary}"));
    assert!(drivers >= 30, "only {drivers} drivers found: {summary}");
}

#[test]
fn the_check_names_every_import_that_breaks_a_rule() {
    let directory = tempfile::tempdir().expect("a temporary tree");
    let root = directory.path();
    let scripts = root.join("scripts/parity");
    fs::create_dir_all(&scripts).expect("the scripts directory");
    let write = |name: &str, text: &str| {
        fs::write(scripts.join(name), text).expect("a fixture module");
    };
    let command_line =
        "import argparse\n\nif __name__ == \"__main__\":\n    argparse.ArgumentParser()\n";
    write(
        "manifest.json",
        r#"{"entries": [{"driver": ["scripts/parity/alpha.py", "--flag"]}]}"#,
    );
    write(
        "repin_plan.json",
        r#"{"stages": [{"drivers": ["gamma.py"]}]}"#,
    );
    write(
        "alpha.py",
        "import shared\nimport alpha_cases\n\n\ndef run():\n    from beta import thing\n",
    );
    write("beta.py", &format!("import shared\n{command_line}"));
    write("gamma.py", "import alpha_cases\n");
    write(
        "debt.py",
        "import sys\n\nif __name__ == \"__main__\":\n    sys.exit(1)\n",
    );
    write("delta.py", &format!("import debt\n{command_line}"));
    write("shared.py", "import json\n");
    write(
        "alpha_cases.py",
        "from __future__ import annotations\nimport json\nfrom typing import Any\nimport shared\nimport pydantic.fields\n",
    );
    write("orphan_scenarios.py", "import json\n");

    let output = check(root);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(
        lines,
        [
            "scripts/parity/orphan_scenarios.py: table without a driver `orphan.py` to own it",
            "scripts/parity/alpha.py:6: driver imports driver `beta`",
            "scripts/parity/alpha_cases.py:4: table imports shared module `shared`",
            "scripts/parity/alpha_cases.py:5: table imports module outside the standard library `pydantic.fields`",
            "scripts/parity/gamma.py:1: imports `alpha_cases`, the table of `alpha.py`",
        ],
        "stderr: {stderr}"
    );
}
