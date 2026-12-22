# AGENTS.md

Read [RULES.md](RULES.md) before any change. It takes precedence over this file.

Mistral Vibe RS is an independent Rust reimplementation of Mistral Vibe. The
goal is parity with the pinned Python reference at public boundaries: commands,
flags, configuration, protocols, persisted state, tool semantics, and
user-visible output. Internal design is free to differ where Rust offers a
stronger one.

## Licensing boundary

Rule R1.2 covers the reference's tool descriptions and docstrings too.

- Reword a message the reference authored (error, notice, label), keeping its
  cause, value, and limit, and record it under "Accepted divergences" in
  `docs/parity.md`.
- Commit only names, JSON pointers, and normalized observations. Captures that
  hold reference text stay in the ignored `.parity/`.
- `crates/vibe-core/src/parity/licensing_tests.rs` fails on 8 consecutive words
  of prose shared with the reference. Rewrite the text instead of adding a line
  to its baseline.

## Quality gates

Run from the workspace root, in Git Bash on Windows:

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
home="$(mktemp -d)"
env -u FORCE_COLOR VIBE_HOME="$home" cargo test --workspace --all-features --no-fail-fast
chmod -R u+w "$home" && rm -rf "$home"
(cd scripts/parity && uvx ruff@0.15.2 check . && uvx mypy==2.4.1)
```

- Routine change: test each crate you changed once, whole rather than filtered
  to a module (other modules read the same fixtures), then run the gates once at
  the end. Benchmark, compare old and new, or rerun a passing test only when
  asked.
- Risky change (persisted state, permissions, concurrency, a public protocol) or
  a bug that is hard to reproduce: check as much as you need to.
- Keep `--all-features`: without it, tests such as `mcp_stdio_e2e.rs` compile to
  nothing and still pass.
- The throwaway `VIBE_HOME` and the unset `FORCE_COLOR` keep your own `~/.vibe`
  and terminal out of the results.
- To reproduce a failure only CI sees, add `env -u MISTRAL_API_KEY
  DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent CI=true` and move
  `.parity/reference-*` aside.
- On Windows, CI replaces `cargo test` with `cargo nextest run --profile ci`,
  then `cargo test --doc`. A test that fails there on a known defect is ignored
  as `"windows: <cause> (US-NNN)"`, and one that cannot run there as
  `"windows by design: <cause>"`.

## The behavioral oracle

- The pin lives in `crates/vibe-core/src/parity.rs` and `scripts/parity/pin.py`,
  nowhere else. `VIBE_REFERENCE` locates the reference checkout, whose path on
  each OS is in the header table of `docs/parity.md`.
- The checkout can sit at any `HEAD`, so read the pin with
  `git show <pin>:<path>`. `python3 scripts/parity/repin.py materialize <sha>`
  builds the environment captures and probes run in.
- In the reference, `vibe/cli-rust/src/` is the terminal client,
  `vibe/app_server/` the session methods, `vibe/acp/` the editor protocol, and
  `harness/` the Unified Harness, its only backend since v3.0.0.
- `repin.py capture <corpus>` is the only way a corpus changes, and
  `repin.py list` names the driver of each. When a replay drifts outside a
  recapture, fix the regression or the environment leak, not the corpus.
- A re-pin is rolling: corpora reach the target one capture at a time while the
  manifest's `transition` lists the rest. `repin.py plan <sha>` gives the order.
- Under `scripts/parity/`, a driver never imports another driver, and its
  `<driver>_cases.py` or `<driver>_scenarios.py` table is pure data that only it
  imports (`import_rules.py`).
- Build a new parity test on `vibe_core::parity::replay`. Every difference is a
  ledger entry (an "Accepted divergences" row, or a gap another row owns) or
  measured debt that `repin.py debt <corpus>` writes on Linux. Debt only shrinks
  while its corpus is unchanged.
- Live probes run on Linux with a materialized environment and skip elsewhere
  without failing. A run that skipped them measured the committed corpora only:
  claim live parity from a Linux run with `VIBE_PARITY_REQUIRE_LIVE=1`.
- Read a part's row in `docs/parity.md` before working on it. When its parity
  moves, update its figures line, its row, and the weighted total in the same
  change; the failing test prints the line to write.

## Architecture

`dependency-layers` in `Cargo.toml` orders the crates, and a test rejects an
edge to a later layer:

1. `vibe-protocol` (JSON-RPC envelopes), `vibe-core` (provider-neutral
   contracts), `vibe-e2e` (test harness, dev-dependency only)
2. `vibe-harness` (the Unified Harness; what a host provides comes through
   traits)
3. `vibe-app-server` (sessions and dispatch), `vibe-voice` (audio)
4. `vibe-cli` and `vibe-acp`, adapters: shared logic belongs one layer down

- Envelope structs in `vibe-protocol` deny unknown fields. The untagged
  `Envelope` relies on it to tell its variants apart.
- A new crate declares `[lints] workspace = true` and opens its root with
  `#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]`.
- Unit tests sit beside the code as `#[cfg(test)] mod <name>_tests;`. `tests/`
  holds integration tests, fixture binaries, and corpora.
- Write US English, but keep a spelling the reference or a dependency publishes:
  `cancelled` stays wherever it names that status.

## Workflow and delivery

- A change is done when the replays it touches pass, `docs/parity.md` states the
  figures they measure, and the quality gates are green. The route is yours.
- Do what was asked. List other work you notice at the end and leave it alone.
- Treat an objection from another agent or a review bot as a claim: confirm it
  in the code or drop it, and keep going.
- Commit with Conventional Commits scoped by crate, such as `fix(core):`, and
  record user-visible changes under `## Unreleased` in `CHANGELOG.md`.
- A release bumps `[workspace.package] version` and rewrites
  `crates/vibe-cli/whats_new.md`. `release_parity_tests.rs` names every other
  copy of the version to update.
- End with what changed, the checks you ran and their results, the live probes
  that skipped, and what is left unverified.
- Shared agent guidance goes here. A `CLAUDE.md` or `CLAUDE.local.md` would hide
  this file from Claude Code.
