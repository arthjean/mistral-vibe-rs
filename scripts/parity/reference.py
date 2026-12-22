from __future__ import annotations

import argparse
import datetime
import json
import os
from pathlib import Path
import subprocess
import sys
from typing import Any, Callable, TypeVar

import materialize
import provenance
from materialize import DEFAULT_CACHE
from pin import EXPECTED_COMMIT, PREVIOUS_COMMIT

__all__ = [
    "DEFAULT_CACHE",
    "INTERPRETER_VARIABLE",
    "OracleError",
    "environment",
    "naming_scenarios",
    "reexecute_pinned",
    "reference_command",
    "reference_interpreter",
    "require_pin",
]

INTERPRETER_VARIABLE = "VIBE_PARITY_PYTHON"

_REEXEC_MARKER = "VIBE_PARITY_PINNED_TREE"

_CALLER_PATH = "VIBE_PARITY_CALLER_PYTHONPATH"

RECORD = "parity/drivers.jsonl"

T = TypeVar("T")


class OracleError(RuntimeError):
    pass


def naming_scenarios(capture: Callable[[dict[str, Any]], T]) -> Callable[[dict[str, Any]], T]:
    def named(scenario: dict[str, Any]) -> T:
        try:
            return capture(scenario)
        except Exception as error:
            raise OracleError(
                f"the driver failed on scenario {scenario.get('name', '<unnamed>')}: "
                f"{type(error).__name__}: {error}"
            ) from error

    return named


RETIRED_FLAGS = {"--allow-unpinned": "--expected-commit"}


class _RetiredFlag(argparse.Action):
    def __call__(self, parser: argparse.ArgumentParser, namespace: Any, values: Any,
                 option_string: str | None = None) -> None:
        replacement = RETIRED_FLAGS.get(option_string or "", "--expected-commit")
        parser.error(
            f"{option_string} is retired; the commit a capture measures is {replacement}, which "
            "defaults to the pin, and an off-pin capture runs only through "
            "`python3 scripts/parity/repin.py capture <corpus> --commit <sha>`"
        )


def add_commit_argument(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--expected-commit", default=EXPECTED_COMMIT)
    for flag in RETIRED_FLAGS:
        parser.add_argument(flag, nargs=0, action=_RetiredFlag, help=argparse.SUPPRESS)


def _target_commit(expected: str | None) -> str:
    try:
        return provenance.expected_commit(expected, EXPECTED_COMMIT)
    except PermissionError as error:
        raise OracleError(str(error)) from None


def _record(commit: str, root: Path) -> None:
    target = Path(os.environ.get("CARGO_TARGET_DIR") or provenance.REPOSITORY / "target")
    if not target.is_absolute():
        target = provenance.REPOSITORY / target
    line = {
        "driver": Path(sys.argv[0]).name,
        "commit": commit,
        "environment": str(root),
        "at": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
    }
    try:
        (target / RECORD).parent.mkdir(parents=True, exist_ok=True)
        with (target / RECORD).open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(line) + "\n")
    except OSError:
        pass


def environment(
    reference: Path, expected: str | None = EXPECTED_COMMIT, *, cache: Path = DEFAULT_CACHE
) -> tuple[str, Path]:
    commit = _target_commit(expected)
    reference = Path(reference)
    attested = (reference / materialize.ATTESTATION).is_file()
    if attested and commit == EXPECTED_COMMIT and PREVIOUS_COMMIT:
        if _attested_commit(reference) == PREVIOUS_COMMIT:
            commit = PREVIOUS_COMMIT
    root = reference.resolve() if attested else materialize.environment_root(commit, cache)
    try:
        materialize.verify(root, commit)
    except materialize.AttestationError as error:
        raise OracleError(str(error)) from None
    _record(commit, root)
    return commit, root


def _attested_commit(root: Path) -> str | None:
    try:
        return json.loads((root / materialize.ATTESTATION).read_text(encoding="utf-8")).get("commit")
    except (OSError, ValueError, AttributeError):
        return None


def require_pin(reference: Path, expected: str | None = EXPECTED_COMMIT) -> str:
    return environment(reference, expected)[0]


def _is_attested_interpreter(candidate: Path, root: Path) -> bool:
    normalized = os.path.normcase(os.path.abspath(candidate.parent))
    return normalized == os.path.normcase(os.path.abspath(materialize.scripts_directory(root)))


def reference_interpreter(
    reference: Path, override: Path | None = None, expected: str | None = EXPECTED_COMMIT
) -> Path:
    _, root = environment(reference, expected)
    found = materialize.interpreter(root)
    for candidate in (override, os.environ.get(INTERPRETER_VARIABLE)):
        if candidate and not _is_attested_interpreter(Path(candidate), root):
            raise OracleError(
                f"{candidate} is not the interpreter of the attested environment {root}; "
                f"captures run only under {found}"
            )
    if not found.is_file():
        raise OracleError(f"the attested environment {root} has no interpreter at {found}")
    return found


def reference_command(
    reference: Path, script: str, expected: str | None = EXPECTED_COMMIT
) -> tuple[str, list[str]]:
    commit, root = environment(reference, expected)
    found = materialize.console_script(root, script)
    if found is None:
        raise OracleError(
            f"no reference entry point `{script}` in {materialize.scripts_directory(root)}; "
            f"rerun `{materialize.materialize_command(commit)}`"
        )
    return commit, [str(found)]


def reexecute_pinned(
    reference: Path,
    expected: str | None = EXPECTED_COMMIT,
    *,
    cache: Path = DEFAULT_CACHE,
    override: Path | None = None,
    source_paths: tuple[Path, ...] = (),
) -> tuple[str, Path]:
    commit, root = environment(reference, expected, cache=cache)
    tree = root / materialize.SOURCE
    if os.environ.get(_REEXEC_MARKER) == str(tree):
        del os.environ[_REEXEC_MARKER]
        caller = os.environ.pop(_CALLER_PATH, None)
        if caller is None:
            del os.environ["PYTHONPATH"]
        else:
            os.environ["PYTHONPATH"] = caller
        if not _imports_pinned_vibe(tree):
            raise OracleError(f"the reference interpreter did not import `vibe` from {tree}")
        return commit, tree
    executable = str(reference_interpreter(root, override, expected))
    environment_variables = dict(os.environ)
    environment_variables[_REEXEC_MARKER] = str(tree)
    caller = environment_variables.get("PYTHONPATH")
    if caller is not None:
        environment_variables[_CALLER_PATH] = caller
    environment_variables["PYTHONPATH"] = os.pathsep.join(
        [str(tree), *(str(tree / path) for path in source_paths), *([caller] if caller else [])]
    )
    command = [executable, str(Path(sys.argv[0]).resolve()), *sys.argv[1:]]
    if os.name == "nt":
        sys.exit(subprocess.run(command, env=environment_variables, check=False).returncode)
    os.execve(executable, command, environment_variables)


def _imports_pinned_vibe(tree: Path) -> bool:
    try:
        import vibe
    except Exception:
        return False
    return Path(vibe.__file__).resolve().is_relative_to(tree.resolve())
