# RULES.md

Every change to Mistral Vibe RS keeps these rules. They win over `AGENTS.md`. Cite the IDs in plans, reviews, and commits.

## 1. The Python reference is the source

- **R1.1** Before writing or changing code that touches a public boundary, open the module of the pinned Python reference that implements the behavior and read it. The checkout is read-only: run captures and probes in the environment `scripts/parity/repin.py` materializes.
- **R1.2** Never invent behavior. Reproduce what the reference does: its names, values, order, limits, and timings. A guess, a memory of how similar tools work, or a plausible default is not a source. Never copy its code, prompts, or messages: `NOTICE` forbids it, so write them in original words.
- **R1.3** When reading has not given the answer, keep digging: callers, argument models, the parity oracles, a live probe. If it still cannot be established, stop and report what is missing instead of filling the gap.
- **R1.4** Name the source of each ported behavior in the report and the commit message: the reference commit and the `path:line`. A line number is valid only for its own commit.
- **R1.5** The owner may decide a divergence from the reference. It holds only once a row under "Accepted divergences" in `docs/parity.md` states it and names it as an owner decision. An agent may propose one, never decide it. This never relaxes the ban on copying in R1.2.

## 2. The code is the only source of truth

- **R2.1** Code, scripts, and configuration carry no comments and no doc comments. Only what a tool reads stays, such as `# noqa`, `# type: ignore`, shebangs, and the module docstrings `argparse` prints as help. Intent goes into names, types, and tests.
- **R2.2** The `README.md` at the root is the only documentation file. `docs/parity.md` stays because the parity tests read it as data. Never write another one: no README in a subdirectory, no new file under `docs/`, no design note, audit, or report, in Markdown or any other format. To learn how something works, read the code and the reference.
- **R2.3** Besides the README, the only Markdown files at the root are `CHANGELOG.md`, which records user-visible changes, and `AGENTS.md` and this file, which instruct agents. Plans and task lists go under `tasks/`. Markdown the binaries embed (prompts, skills, `whats_new.md`) and test fixtures are product files, not documentation. Evidence for a change goes in its commit message.
