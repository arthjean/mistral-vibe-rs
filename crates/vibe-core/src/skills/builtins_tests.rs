use super::builtins::builtin_skills;

#[test]
fn the_vibe_body_names_the_running_version() {
    let skills = builtin_skills();
    let vibe = &skills["vibe"];
    assert!(
        vibe.body.contains(&format!(
            "{}/blob/v{}/",
            env!("CARGO_PKG_REPOSITORY"),
            env!("CARGO_PKG_VERSION")
        )),
        "the documentation URL carries the declared repository and the workspace version"
    );
    for placeholder in ["__VERSION__", "__REPOSITORY__"] {
        assert!(
            !vibe.body.contains(placeholder),
            "{placeholder} is fully substituted"
        );
    }
}

#[test]
fn the_vibe_body_documents_the_worktree_flag() {
    let skills = builtin_skills();
    let vibe = &skills["vibe"];
    for stated in [
        "`--worktree <name>`",
        "managed root",
        "reuses it when one is already there",
        "trusts that directory without asking",
        "only a worktree it created itself",
    ] {
        assert!(
            vibe.body.contains(stated),
            "the vibe body does not state {stated:?}"
        );
    }
}
