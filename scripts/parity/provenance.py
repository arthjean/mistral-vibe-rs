from __future__ import annotations

import hashlib
import json
import math
import os
from pathlib import Path
import sys
from typing import Any

REPOSITORY = Path(__file__).resolve().parents[2]

MANIFEST_RELATIVE = "scripts/parity/manifest.json"
MANIFEST = REPOSITORY / MANIFEST_RELATIVE

MANIFEST_SCHEMA = 1

CAPTURE_VARIABLE = "VIBE_PARITY_REPIN_COMMIT"

FLOOR_RATIO = 0.95

METADATA_KEYS = frozenset(
    {
        "commit",
        "note",
        "platform",
        "reference",
        "referenceCommit",
        "schemaVersion",
        "unavailable",
        "version",
    }
)

PORT_FLAGS = ("--server", "--agent", "--binary", "--live-binary", "--vibe", "--vibe-acp")


def recorded_commit(corpus: Any) -> str | None:
    if not isinstance(corpus, dict):
        return None
    reference = corpus.get("reference")
    if isinstance(reference, dict) and isinstance(reference.get("commit"), str):
        return reference["commit"]
    for key in ("referenceCommit", "commit"):
        if isinstance(corpus.get(key), str):
            return corpus[key]
    return None


def names_reference(corpus: Any) -> bool:
    return isinstance(corpus, dict) and (
        "reference" in corpus or recorded_commit(corpus) is not None
    )


def families(corpus: Any) -> dict[str, int]:
    if not isinstance(corpus, dict):
        return {}
    return {
        key: len(value)
        for key, value in sorted(corpus.items())
        if key not in METADATA_KEYS and isinstance(value, (list, dict))
    }


def minimum_floor(count: int) -> int:
    return math.ceil(count * FLOOR_RATIO)


def raised_floors(previous: dict[str, int], counts: dict[str, int]) -> dict[str, int]:
    return {
        family: max(previous.get(family, 0), minimum_floor(count))
        for family, count in counts.items()
    } | {family: floor for family, floor in previous.items() if family not in counts}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_manifest(path: Path = MANIFEST) -> dict[str, Any]:
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if manifest.get("schemaVersion") != MANIFEST_SCHEMA:
        raise ValueError(
            f"{path} is at schema {manifest.get('schemaVersion')}, not {MANIFEST_SCHEMA}"
        )
    return manifest


def manifest_paths(path: Path = MANIFEST) -> dict[Path, str]:
    try:
        manifest = load_manifest(path)
    except (OSError, ValueError) as error:
        sys.exit(f"cannot read the parity manifest {path}: {error}")
    return {
        (REPOSITORY / entry["corpus"]).resolve(): entry["corpus"]
        for entry in manifest["entries"]
    }


def port_output(output: Path | None, default: Path, **flags: Any) -> Path:
    given = [
        "--" + name.replace("_", "-") for name, value in flags.items() if value is not None
    ]
    if not given:
        return output if output is not None else default
    if output is None:
        sys.exit(
            f"port-mode capture needs `--output` outside the manifest paths: {given[0]} "
            "drives this port, and the default output is a committed corpus"
        )
    listed = manifest_paths().get(output.resolve())
    if listed is not None:
        sys.exit(
            f"port-mode capture would overwrite the committed corpus {listed}: {given[0]} "
            "drives this port; pass `--output` outside the manifest paths"
        )
    return output


def expected_commit(requested: str | None, pinned: str) -> str:
    sanctioned = os.environ.get(CAPTURE_VARIABLE)
    if sanctioned:
        return sanctioned
    if requested == pinned:
        return pinned
    shown = f"`{requested}`" if requested else "any commit"
    raise PermissionError(
        f"a capture asked for {shown} instead of the pinned {pinned}; an off-pin capture runs "
        "only through `python3 scripts/parity/repin.py capture <corpus> --commit <sha>`, which "
        "records the commit in the manifest"
    )
