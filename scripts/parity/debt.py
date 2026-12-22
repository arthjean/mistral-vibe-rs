from __future__ import annotations

import functools
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Any

REPOSITORY = Path(__file__).resolve().parents[2]

DIRECTORY = REPOSITORY / "scripts" / "parity" / "debt"

SCHEMA = 2

LEVELS = ("exact", "values", "shape")

MEASURE = "VIBE_PARITY_DEBT_MEASURE"

MINIMUM_RUNS = 2

Tallies = dict[str, dict[str, dict[str, Any]]]


def count_of(group: Any) -> int:
    return group["count"] if isinstance(group, dict) else group


def sound_group(group: Any) -> bool:
    def positive(count: Any) -> bool:
        return isinstance(count, int) and not isinstance(count, bool) and count > 0

    if not isinstance(group, dict):
        return positive(group)
    fingerprint = group.get("fingerprint")
    return (
        set(group) == {"count", "level", "fingerprint"}
        and positive(group["count"])
        and group["level"] in LEVELS
        and isinstance(fingerprint, str)
        and re.fullmatch(r"[0-9a-f]{16}", fingerprint) is not None
    )


class DebtError(RuntimeError):
    pass


def path_of(corpus: str) -> Path:
    relative = corpus.removeprefix("crates/")
    return DIRECTORY / relative.replace("/", "--")


def relative(path: Path) -> str:
    return path.relative_to(REPOSITORY).as_posix()


def generalize(pointer: str) -> str:
    return "/".join("*" if segment.isdigit() and segment.isascii() else segment for segment in pointer.split("/"))


def document(corpus: str, measured_against: str, tallies: Tallies) -> dict[str, Any]:
    return {
        "schemaVersion": SCHEMA,
        "corpus": corpus,
        "measuredAgainst": measured_against,
        "tallies": tallies,
    }


def render(content: dict[str, Any]) -> str:
    return json.dumps(content, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def sha256(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def problems(content: Any, corpus: str, measured_against: str) -> list[str]:
    found = []
    if not isinstance(content, dict):
        return ["it is not a JSON object"]
    if content.get("schemaVersion") != SCHEMA:
        found.append(f"its schemaVersion is not {SCHEMA}")
    if content.get("corpus") != corpus:
        found.append(f"it names the corpus {content.get('corpus')!r}")
    if content.get("measuredAgainst") != measured_against:
        found.append(f"it was measured against {content.get('measuredAgainst')!r}")
    tallies = content.get("tallies")
    if not isinstance(tallies, dict):
        return [*found, "it holds no tallies"]
    if not tallies:
        found.append("it holds no tallies; a corpus without debt keeps no file")
    for heading, scenarios in tallies.items():
        if not isinstance(scenarios, dict) or not scenarios:
            found.append(f"`{heading}` holds no scenarios")
            continue
        for scenario, pointers in scenarios.items():
            if not isinstance(pointers, dict) or not pointers:
                found.append(f"`{heading}` {scenario} holds no pointers")
                continue
            for pointer, group in pointers.items():
                if not pointer.startswith("/") or generalize(pointer) != pointer:
                    found.append(f"`{heading}` {scenario} {pointer} is not a pointer with its indices generalized")
                if not sound_group(group):
                    found.append(
                        f"`{heading}` {scenario} {pointer} declares no positive count, or a pin that is not "
                        "a level and a 16-digit fingerprint"
                    )
    return found


def named_in_sources(heading: str) -> bool:
    literal = f'"{heading}"'
    for path in (REPOSITORY / "crates").rglob("*.rs"):
        try:
            if literal in path.read_text(encoding="utf-8"):
                return True
        except (OSError, UnicodeDecodeError):
            continue
    return False


def verify(entry: dict[str, Any], corpus_sha256: str, headings: set[str]) -> list[str]:
    corpus = entry["corpus"]
    record = entry.get("debt")
    path = path_of(corpus)
    if record is None:
        if path.exists():
            return [f"{relative(path)} is the debt of {corpus}, which the manifest records no debt for"]
        return []
    command = f"`python3 scripts/parity/repin.py debt {corpus}`"
    if set(record) != {"sha256", "measuredAgainst"}:
        return [f"{corpus}: the manifest's debt record holds {sorted(record)}, not sha256 and measuredAgainst"]
    found = []
    if record["measuredAgainst"] != corpus_sha256:
        found.append(f"{corpus} was recaptured since its debt was measured; measure it again with {command}")
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as error:
        return [*found, f"{relative(path)} is unreadable ({error}); {command} writes it"]
    if sha256(text) != record["sha256"]:
        found.append(f"{relative(path)} changed outside {command}, the only sanctioned way to change a debt")
    try:
        content = json.loads(text)
    except ValueError as error:
        return [*found, f"{relative(path)} is not JSON: {error}"]
    found.extend(f"{relative(path)}: {problem}" for problem in problems(content, corpus, record["measuredAgainst"]))
    for heading in sorted((content.get("tallies") or {}).keys() - headings):
        if not named_in_sources(heading):
            found.append(
                f"{relative(path)} keeps a debt for `{heading}`, which neither a line of the figures "
                "table nor a Rust source of the workspace names"
            )
    return found


def orphans(listed: set[str]) -> list[str]:
    owned = {path_of(corpus).name for corpus in listed}
    return [
        f"{relative(path)} belongs to no corpus the manifest lists; remove it"
        for path in sorted(DIRECTORY.glob("*.json"))
        if path.name not in owned
    ]


@functools.cache
def package_of(test_file: str) -> tuple[str, Path]:
    directory = (REPOSITORY / test_file).parent
    while directory != REPOSITORY and not (directory / "Cargo.toml").is_file():
        directory = directory.parent
    manifest = directory / "Cargo.toml"
    match = re.search(r'^name\s*=\s*"([^"]+)"', manifest.read_text(encoding="utf-8"), re.M)
    if not match:
        raise DebtError(f"{relative(manifest)} names no package")
    return match.group(1), directory


def invocation(test_file: str) -> tuple[str, list[str], str | None]:
    package, directory = package_of(test_file)
    path = (REPOSITORY / test_file).relative_to(directory)
    if path.parts[0] == "tests" and len(path.parts) == 2:
        return package, ["--test", path.stem], None
    if path.parts[0] != "src":
        raise DebtError(f"{test_file} is neither an integration test nor a module of src/")
    module = "::".join(path.with_suffix("").parts[1:])
    target = ["--lib"] if (directory / "src" / "lib.rs").is_file() else ["--bins"]
    return package, target, f"{module}::"


@functools.cache
def sources() -> tuple[tuple[Path, str], ...]:
    found = []
    for path in sorted((REPOSITORY / "crates").rglob("*.rs")):
        try:
            found.append((path, path.read_text(encoding="utf-8")))
        except (OSError, UnicodeDecodeError):
            continue
    return tuple(found)


def including(path: Path, package: Path) -> list[str]:
    inside = path.relative_to(package)
    if inside.parts[0] == "src" or (inside.parts[0] == "tests" and len(inside.parts) == 2):
        return [relative(path)]
    if inside.parts[0] != "tests":
        return []
    tests = package / "tests"
    top = inside.parts[1].removesuffix(".rs")
    nested = len(inside.parts) == 3 and inside.name != "mod.rs"
    module = path.stem
    found = []
    for candidate, text in sources():
        if candidate.parent.name != "tests" or candidate.parent.parent.parent != REPOSITORY / "crates":
            continue
        attributes = re.findall(r'#\[path\s*=\s*"([^"]+)"\s*\]', text)
        if any((candidate.parent / attribute).resolve() == path.resolve() for attribute in attributes):
            found.append(relative(candidate))
            continue
        if candidate.parent != tests or not re.search(rf"^\s*(?:pub\s+)?mod\s+{re.escape(top)}\s*;", text, re.M):
            continue
        if nested:
            parent = tests / top / "mod.rs"
            declared = parent.is_file() and re.search(
                rf"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+{re.escape(module)}\s*;",
                parent.read_text(encoding="utf-8"),
                re.M,
            )
            if not declared:
                continue
        found.append(relative(candidate))
    return found


def readers(corpus: str, test_file: str) -> list[str]:
    target = REPOSITORY / corpus
    found = {test_file}
    for path, text in sources():
        _, package = package_of(relative(path))
        spellings = {
            corpus,
            target.relative_to(package).as_posix() if target.is_relative_to(package) else corpus,
            Path(os.path.relpath(target, path.parent)).as_posix(),
        }
        if any(f'"{spelling}"' in text for spelling in spellings):
            found.update(including(path, package))
    return sorted(found)


def measurements_directory(records: Path) -> Path:
    return records / "debt"


def run_tests(test_files: list[str], records: Path, measure: bool, log: Path) -> int:
    groups: dict[tuple[str, tuple[str, ...]], list[str]] = {}
    for test_file in sorted(set(test_files)):
        package, target, module = invocation(test_file)
        filters = groups.setdefault((package, tuple(target)), [])
        if module is not None:
            filters.append(module)
    status = 0
    home = Path(tempfile.mkdtemp(prefix="vibe-debt-home-"))
    try:
        environment = {
            key: value for key, value in os.environ.items() if key not in {"FORCE_COLOR", "MISTRAL_API_KEY", MEASURE}
        }
        environment["VIBE_HOME"] = str(home)
        environment["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=/nonexistent"
        if measure:
            environment[MEASURE] = "1"
        with log.open("a", encoding="utf-8") as output:
            for (package, arguments), filters in groups.items():
                command = [
                    "cargo", "test", "-p", package, "--all-features", *arguments, "--",
                    *filters, "--test-threads=1",
                ]
                output.write(f"$ {' '.join(command)}\n")
                output.flush()
                completed = subprocess.run(
                    command, cwd=REPOSITORY, env=environment, stdout=output, stderr=subprocess.STDOUT, check=False
                )
                if completed.returncode and not status:
                    status = completed.returncode
    finally:
        shutil.rmtree(home, ignore_errors=True)
    return status


def read_measurements(records: Path) -> dict[str, Tallies]:
    found: dict[str, Tallies] = {}
    for path in sorted(measurements_directory(records).glob("*.json")):
        content = json.loads(path.read_text(encoding="utf-8"))
        tallies = found.setdefault(content["corpus"], {})
        if content["heading"] in tallies:
            raise DebtError(f"two replays measured `{content['heading']}` over {content['corpus']}")
        if content["groups"]:
            tallies[content["heading"]] = content["groups"]
    return found


def pinned(runs: list[dict[str, Tallies]]) -> dict[str, Tallies]:
    agreed: dict[str, Tallies] = {}
    for corpus, tallies in runs[0].items():
        for heading, scenarios in tallies.items():
            for scenario, pointers in scenarios.items():
                for pointer, group in pointers.items():
                    measured = [run[corpus][heading][scenario][pointer] for run in runs]
                    declared: Any = count_of(group)
                    if all(isinstance(each, dict) for each in measured):
                        for level in LEVELS:
                            fingerprints = {each["fingerprints"][level] for each in measured}
                            if len(fingerprints) == 1:
                                declared = {"count": declared, "level": level, "fingerprint": fingerprints.pop()}
                                break
                    agreed.setdefault(corpus, {}).setdefault(heading, {}).setdefault(scenario, {})[pointer] = declared
    return agreed


def measure(test_files: list[str], records: Path, runs: int, log: Path) -> dict[str, Tallies]:
    if runs < MINIMUM_RUNS:
        raise DebtError(f"a debt is measured at least {MINIMUM_RUNS} times, so a count that moves between runs is caught")
    first: dict[str, Tallies] | None = None
    every: list[dict[str, Tallies]] = []
    for run in range(1, runs + 1):
        shutil.rmtree(measurements_directory(records), ignore_errors=True)
        status = run_tests(test_files, records, measure=True, log=log)
        if status:
            raise DebtError(
                f"measuring run {run} failed (exit {status}), so its ledgers are not sound enough to measure "
                f"over; read {log}"
            )
        measured = read_measurements(records)
        every.append(measured)
        if first is None:
            first = measured
        elif counts(measured) != counts(first):
            moved = sorted(
                f"{corpus} `{heading}` {scenario} {pointer}"
                for corpus in set(first) | set(measured)
                for heading, scenario, pointer in groups_moved(first.get(corpus, {}), measured.get(corpus, {}))
            )
            raise DebtError(
                f"run {run} measured another debt than run 1, so the replay counts something the load moves: "
                + "; ".join(moved[:10])
            )
    return pinned(every) if every else {}


def counts(measured: dict[str, Tallies]) -> dict[str, Tallies]:
    return {
        corpus: {
            heading: {
                scenario: {pointer: count_of(group) for pointer, group in pointers.items()}
                for scenario, pointers in scenarios.items()
            }
            for heading, scenarios in tallies.items()
        }
        for corpus, tallies in measured.items()
    }


def groups_moved(left: Tallies, right: Tallies) -> list[tuple[str, str, str]]:
    keys = {
        (heading, scenario, pointer)
        for tallies in (left, right)
        for heading, scenarios in tallies.items()
        for scenario, pointers in scenarios.items()
        for pointer in pointers
    }
    count = lambda tallies, key: count_of(tallies.get(key[0], {}).get(key[1], {}).get(key[2], 0))  # noqa: E731
    return sorted(key for key in keys if count(left, key) != count(right, key))


def ratchet(previous: Tallies | None, measured: Tallies, unchanged: bool) -> tuple[list[str], list[str]]:
    previous = previous or {}
    grown: list[str] = []
    shrunk: list[str] = []
    for heading, scenario, pointer in groups_moved(previous, measured):
        before = count_of(previous.get(heading, {}).get(scenario, {}).get(pointer, 0))
        after = count_of(measured.get(heading, {}).get(scenario, {}).get(pointer, 0))
        line = f"`{heading}` {scenario} {pointer}: {before} -> {after}"
        (grown if after > before else shrunk).append(line)
    return grown, shrunk


def write(entry: dict[str, Any], corpus_sha256: str, measured: Tallies) -> tuple[list[str], list[str]]:
    corpus = entry["corpus"]
    path = path_of(corpus)
    record = entry.get("debt")
    previous = None
    if record is not None and path.is_file():
        previous = json.loads(path.read_text(encoding="utf-8")).get("tallies")
    unchanged = record is not None and record.get("measuredAgainst") == corpus_sha256
    grown, shrunk = ratchet(previous, measured, unchanged)
    if unchanged and grown:
        raise DebtError(
            f"{corpus} has not changed since its debt was measured, so these differences are regressions "
            "of the port to fix, not debt to record:\n  " + "\n  ".join(grown)
        )
    if not measured:
        path.unlink(missing_ok=True)
        entry.pop("debt", None)
        return grown, shrunk
    text = render(document(corpus, corpus_sha256, measured))
    path.parent.mkdir(parents=True, exist_ok=True)
    staged = path.with_suffix(".json.tmp")
    staged.write_text(text, encoding="utf-8", newline="\n")
    staged.replace(path)
    entry["debt"] = {"sha256": sha256(text), "measuredAgainst": corpus_sha256}
    return grown, shrunk


def summary(measured: Tallies) -> str:
    groups = sum(len(pointers) for scenarios in measured.values() for pointers in scenarios.values())
    differences = sum(
        count_of(group) for scenarios in measured.values() for pointers in scenarios.values() for group in pointers.values()
    )
    pins = sum(
        isinstance(group, dict) for scenarios in measured.values() for pointers in scenarios.values() for group in pointers.values()
    )
    return f"{differences} differences in {groups} groups ({pins} pinned) over {len(measured)} replays"


if __name__ == "__main__":
    sys.exit("debt.py is a shared module; run `python3 scripts/parity/repin.py debt <corpus>`")
