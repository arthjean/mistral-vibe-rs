#!/usr/bin/env python3
"""Capture the tool surface the pinned Python reference publishes.

The reference checkout is a read-only behavioral oracle. This script reads the
tool names it publishes for the running platform, the ``parameters`` object each
one sends to the model, and a set of argument fixtures with the verdict Pydantic
gives them. The Rust differential runner replays that corpus.

The corpus is a local artifact only: it holds reference-authored description
text, which ``NOTICE`` forbids shipping, so it is written to a gitignored path
and never committed.

Usage::

    scripts/parity/tool_surface.py --reference /path/to/reference
    scripts/parity/tool_surface.py --probe-endpoint   # needs MISTRAL_API_KEY

``VIBE_REFERENCE`` sets the checkout for machines that do not hold it at the
default path; ``--reference`` wins over it.

The wrapper re-executes itself with the reference interpreter, importing the
pinned commit extracted with ``git archive`` (``scripts/parity/reference.py``).
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
from pathlib import Path
import platform
import sys
import tempfile
from typing import Any

from pin import DEFAULT_REFERENCE
from reference import OracleError, reexecute_pinned
from reference import add_commit_argument

SCHEMA_VERSION = 5
DIGEST_SCHEMA_VERSION = 1
FIXTURES_SCHEMA_VERSION = 2
GATES_SCHEMA_VERSION = 1
QUADRANTS_SCHEMA_VERSION = 1

GATE_CASES: tuple[tuple[str, list[str], list[str]], ...] = (
    ("neither-list", [], []),
    ("blank-enabled", ["  "], []),
    ("uncompilable-enabled", ["re:("], []),
    ("blank-and-glob-enabled", ["  ", "read_*"], []),
    ("regex-enabled", ["re:read_.*"], []),
    ("blank-disabled", [], ["  "]),
    ("uncompilable-disabled", [], ["re:("]),
    ("glob-disabled", [], ["read_*"]),
    ("both-lists-match", ["read_*"], ["read_file"]),
    ("both-lists-written", ["read_*", "write_file"], ["  "]),
)
QUADRANT_CASES: tuple[tuple[str, bool, bool], ...] = (
    ("rollout-off-gate-on", False, True),
    ("rollout-off-gate-off", False, False),
    ("rollout-on-gate-on", True, True),
    ("rollout-on-gate-off", True, False),
)
DEFAULT_OUTPUT = Path(".parity/tool-surface-corpus.json")
DEFAULT_DIGEST = Path("crates/vibe-app-server/tests/tool-surface/digest.json")
DEFAULT_FIXTURES = Path("crates/vibe-app-server/tests/tool-surface/fixtures.json")
DEFAULT_GATES = Path("crates/vibe-app-server/tests/tool-surface/gates.json")
DEFAULT_QUADRANTS = Path("crates/vibe-app-server/tests/tool-surface/quadrants.json")
DESCRIBED = "<described>"
PROBE_ENDPOINT = "https://api.mistral.ai/v1/chat/completions"
PROBE_MODEL = "mistral-medium-3.5"
UNEXPECTED_KEY = "__unexpected__"


def capture_tools() -> tuple[list[dict[str, Any]], dict[str, Any]]:
    from vibe.core.config import VibeConfigSchema
    from vibe.core.config.harness_files import init_harness_files_manager
    from vibe.core.tools.manager import ToolManager

    init_harness_files_manager()
    config = VibeConfigSchema()
    with tempfile.TemporaryDirectory() as workdir:
        def surface(rollout_config: Any, *, runtime_enabled: bool) -> dict[str, Any]:
            manager = ToolManager(
                lambda: rollout_config,
                defer_mcp=True,
                cwd=Path(workdir),
                local_managed_shell_runtime_enabled=runtime_enabled,
            )
            return manager.available_tools

        available = surface(config, runtime_enabled=True)
        tools = [
            {"name": name, "parameters": available[name].get_parameters()}
            for name in sorted(available)
        ]
        fixtures = [
            fixture
            for name in sorted(available)
            for fixture in argument_fixtures(name, available[name])
        ]
        multi_rejections = [
            probe
            for name in sorted(available)
            for probe in multi_argument_probes(name, available[name])
        ]
        managed_available = surface(
            VibeConfigSchema(managed_shell_tools_enabled=True), runtime_enabled=True
        )
        managed_tools = [
            {"name": name, "parameters": managed_available[name].get_parameters()}
            for name in sorted(managed_available)
        ]
        gates = [
            {
                "case": case,
                "enabledTools": list(enabled),
                "disabledTools": list(disabled),
                "names": sorted(
                    surface(
                        VibeConfigSchema(
                            enabled_tools=list(enabled),
                            disabled_tools=list(disabled),
                        ),
                        runtime_enabled=True,
                    )
                ),
            }
            for case, enabled, disabled in GATE_CASES
        ]
        quadrants = [
            quadrant_record(
                case,
                rollout,
                runtime_enabled,
                surface(
                    VibeConfigSchema(managed_shell_tools_enabled=rollout),
                    runtime_enabled=runtime_enabled,
                ),
            )
            for case, rollout, runtime_enabled in QUADRANT_CASES
        ]
    conditions = {
        "managedShellRollout": False,
        "managedShellRolloutCaptured": True,
        "localManagedShellRuntimeEnabled": True,
        "quadrantsCaptured": len(QUADRANT_CASES),
        "enabledTools": list(config.enabled_tools),
        "disabledTools": list(config.disabled_tools),
    }
    return tools, {
        "conditions": conditions,
        "fixtures": fixtures,
        "gates": gates,
        "quadrants": quadrants,
        "multiRejections": multi_rejections,
        "managedTools": managed_tools,
        "windowsTools": capture_windows_tools(),
    }


def quadrant_record(
    case: str, rollout: bool, runtime_enabled: bool, available: dict[str, Any]
) -> dict[str, Any]:
    shell = {
        name: tool_class.__name__
        for name, tool_class in available.items()
        if getattr(tool_class, "shell_rollout", None) is not None
    }
    return {
        "case": case,
        "managedShellRollout": rollout,
        "localManagedShellRuntimeEnabled": runtime_enabled,
        "names": sorted(available),
        "shellNames": sorted(shell),
        "shellClasses": dict(sorted(shell.items())),
    }


def capture_windows_tools() -> list[dict[str, Any]]:
    from vibe.core.tools.base import BaseTool
    from vibe.core.tools.builtins import git_bash, windows_shell

    captured: list[dict[str, Any]] = []
    for family, module in (("git_bash", git_bash), ("powershell", windows_shell)):
        ranked: dict[str, tuple[tuple[int, int], Any]] = {}
        for index, value in enumerate(vars(module).values()):
            if (
                not isinstance(value, type)
                or not issubclass(value, BaseTool)
                or value.__module__ != module.__name__
            ):
                continue
            tool: Any = value
            name = tool.get_name()
            rank = (tool.selection_priority, index)
            if name not in ranked or rank > ranked[name][0]:
                ranked[name] = (rank, tool)
        captured.extend(
            {
                "family": family,
                "name": name,
                "parameters": tool_class.get_parameters(),
            }
            for name, (_rank, tool_class) in sorted(ranked.items())
        )
    return captured


def resolve_ref(schema: dict[str, Any], root: dict[str, Any]) -> dict[str, Any]:
    seen = 0
    while "$ref" in schema and seen < 16:
        name = str(schema["$ref"]).removeprefix("#/$defs/")
        schema = root.get("$defs", {}).get(name, {})
        seen += 1
    return schema


def concrete_branch(schema: dict[str, Any], root: dict[str, Any]) -> dict[str, Any]:
    schema = resolve_ref(schema, root)
    for branch in schema.get("anyOf", []):
        resolved = resolve_ref(branch, root)
        if resolved.get("type") != "null":
            return resolved
    return schema


def sample_value(schema: dict[str, Any], root: dict[str, Any], depth: int = 0) -> Any:
    schema = concrete_branch(schema, root)
    if depth > 8:
        return None
    if enum := schema.get("enum"):
        return enum[0]
    declared = schema.get("type")
    if isinstance(declared, list):
        declared = next((entry for entry in declared if entry != "null"), None)
    match declared:
        case "string":
            return "sample"
        case "integer":
            return max(1, int(schema.get("minimum", 1)))
        case "number":
            return 1.5
        case "boolean":
            return True
        case "array":
            item = schema.get("items", {"type": "string"})
            count = max(1, int(schema.get("minItems", 1)))
            return [sample_value(item, root, depth + 1) for _ in range(count)]
        case "object":
            return {
                name: sample_value(subschema, root, depth + 1)
                for name, subschema in schema.get("properties", {}).items()
                if name in schema.get("required", [])
            }
        case _:
            return "sample"


def mismatched_value(schema: dict[str, Any], root: dict[str, Any]) -> Any:
    schema = concrete_branch(schema, root)
    declared = schema.get("type")
    if isinstance(declared, list):
        declared = next((entry for entry in declared if entry != "null"), None)
    match declared:
        case "string":
            return 17
        case "integer" | "number":
            return "seventeen"
        case "boolean":
            return "yes"
        case "array":
            return {"not": "an array"}
        case _:
            return []


def render_pointer(location: tuple[Any, ...]) -> str:
    rendered = "$"
    for step in location:
        if isinstance(step, int):
            rendered += f"[{step}]"
        else:
            rendered += f".{step}"
    return rendered


def rejection_summary(
    name: str, tool_class: Any, payload: dict[str, Any], error: Exception
) -> dict[str, Any]:
    locations = [
        tuple(entry.get("loc", ())) for entry in getattr(error, "errors", lambda: [])()
    ]
    text = ""
    kind = type(error).__name__
    try:
        config_class = tool_class._get_tool_config_class()
        instance = tool_class.from_config(config_class)
        stream = instance.invoke(**payload)

        async def advance() -> None:
            async for _ in stream:
                break

        asyncio.run(advance())
    except Exception as wrapped:  # noqa: BLE001
        kind = type(wrapped).__name__
        text = str(wrapped)
    return {
        "error": kind,
        "namesTool": name in text,
        "arguments": sorted(
            {str(location[0]) for location in locations if location and isinstance(location[0], str)}
        ),
        "pointers": sorted({render_pointer(location) for location in locations}),
        "digest": {
            "prose": len(text),
            "sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
        },
    }


def multi_argument_probes(name: str, tool_class: Any) -> list[dict[str, Any]]:
    root = tool_class.get_parameters()
    properties: dict[str, Any] = root.get("properties", {})
    if len(properties) < 2:
        return []
    required: list[str] = list(root.get("required", []))
    payload = {field: sample_value(properties[field], root) for field in required} | {
        field: mismatched_value(subschema, root)
        for field, subschema in properties.items()
    }
    try:
        tool_class.validate_arguments(payload)
    except Exception as error:  # noqa: BLE001
        rejection = rejection_summary(name, tool_class, payload, error)
    else:
        return []
    if len(rejection["pointers"]) < 2:
        return []
    return [
        {
            "tool": name,
            "case": "mismatched-every-property",
            "arguments": payload,
            "rejection": rejection,
        }
    ]


def argument_fixtures(name: str, tool_class: Any) -> list[dict[str, Any]]:
    root = tool_class.get_parameters()
    properties: dict[str, Any] = root.get("properties", {})
    required: list[str] = list(root.get("required", []))
    valid = {field: sample_value(properties[field], root) for field in required}

    candidates: list[tuple[str, Any]] = [("required-only", valid)]
    for field in required:
        candidates.append((f"missing-{field}", {k: v for k, v in valid.items() if k != field}))
    for field, subschema in properties.items():
        candidates.append((f"mismatched-{field}", valid | {field: mismatched_value(subschema, root)}))
        candidates.append((f"null-{field}", valid | {field: None}))
        concrete = concrete_branch(subschema, root)
        if concrete.get("enum"):
            candidates.append((f"unknown-enum-{field}", valid | {field: "__not_a_member__"}))
        if concrete.get("type") == "array":
            candidates.append((f"empty-{field}", valid | {field: []}))
            item = concrete_branch(concrete.get("items", {}), root)
            if item.get("type") == "object" and item.get("required"):
                incomplete = sample_value(item, root)
                incomplete.pop(item["required"][0], None)
                candidates.append((f"incomplete-item-{field}", valid | {field: [incomplete]}))
    candidates.append(("unexpected-key", valid | {UNEXPECTED_KEY: 1}))

    fixtures = []
    for case, payload in candidates:
        try:
            tool_class.validate_arguments(payload)
        except Exception as error:  # noqa: BLE001
            fixtures.append(
                {
                    "tool": name,
                    "case": case,
                    "arguments": payload,
                    "accepted": False,
                    "rejection": rejection_summary(name, tool_class, payload, error),
                }
            )
        else:
            fixtures.append(
                {"tool": name, "case": case, "arguments": payload, "accepted": True}
            )
    return fixtures


def canonicalize(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: DESCRIBED if key == "description" and isinstance(item, str) else canonicalize(item)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [canonicalize(item) for item in value]
    return value


def build_digest(corpus: dict[str, Any]) -> dict[str, Any]:
    windows: dict[str, dict[str, Any]] = {}
    for tool in corpus["windowsTools"]:
        windows.setdefault(tool["family"], {})[tool["name"]] = canonicalize(tool["parameters"])
    return {
        "schemaVersion": DIGEST_SCHEMA_VERSION,
        "referenceCommit": corpus["reference"]["commit"],
        "platform": corpus["platform"],
        "note": (
            "Canonical tool-surface digest: published names and schema structure only, with "
            "every description replaced by a sentinel so no reference prose is committed. "
            "Regenerate with scripts/parity/tool_surface.py --digest when the pinned reference "
            "moves."
        ),
        "tools": {tool["name"]: canonicalize(tool["parameters"]) for tool in corpus["tools"]},
        "managedTools": {
            tool["name"]: canonicalize(tool["parameters"]) for tool in corpus["managedTools"]
        },
        "windowsTools": windows,
    }


def build_fixtures(corpus: dict[str, Any]) -> dict[str, Any]:
    return {
        "schemaVersion": FIXTURES_SCHEMA_VERSION,
        "referenceCommit": corpus["reference"]["commit"],
        "platform": corpus["platform"],
        "note": (
            "Argument fixtures with the verdict the reference Pydantic gave them. Payloads and "
            "case names are authored by scripts/parity/tool_surface.py; the captured values are "
            "the accepted flag and, for a rejection, the shape of the error the model reads: its "
            "type, whether it names the tool, which arguments it objected to, and a digest of "
            "the text. multiArgument holds the same measurement for payloads breaking more "
            "than one argument at once, which is what says whether a rejection names every "
            "argument or only the first. Schemas come from digest.json. Regenerate with "
            "scripts/parity/tool_surface.py --fixtures when the pinned reference moves."
        ),
        "fixtures": sorted(
            (
                {
                    "tool": fixture["tool"],
                    "case": fixture["case"],
                    "arguments": fixture["arguments"],
                    "accepted": fixture["accepted"],
                }
                | ({} if fixture["accepted"] else {"rejection": fixture["rejection"]})
                for fixture in corpus["fixtures"]
            ),
            key=lambda fixture: (fixture["tool"], fixture["case"]),
        ),
        "multiArgument": sorted(
            corpus["multiRejections"],
            key=lambda probe: (probe["tool"], probe["case"]),
        ),
    }


def build_gates(corpus: dict[str, Any]) -> dict[str, Any]:
    return {
        "schemaVersion": GATES_SCHEMA_VERSION,
        "referenceCommit": corpus["reference"]["commit"],
        "platform": corpus["platform"],
        "note": (
            "Published tool names per `enabled_tools` and `disabled_tools` pair, captured from "
            "the pinned reference by scripts/parity/tool_surface.py. The lists are authored "
            "here; the names are the reference's answer. Regenerate with "
            "scripts/parity/tool_surface.py --gates when the pinned reference moves."
        ),
        "gates": corpus["gates"],
    }


def build_quadrants(corpus: dict[str, Any]) -> dict[str, Any]:
    return {
        "schemaVersion": QUADRANTS_SCHEMA_VERSION,
        "referenceCommit": corpus["reference"]["commit"],
        "platform": corpus["platform"],
        "note": (
            "Published tool names per managed-shell rollout and runtime gate, captured from the "
            "pinned reference by scripts/parity/tool_surface.py. The two flags are authored "
            "here; the names and the class serving each shell name are the reference's answer. "
            "Regenerate with scripts/parity/tool_surface.py --quadrants when the pinned "
            "reference moves."
        ),
        "quadrants": corpus["quadrants"],
    }


def probe_endpoint(tools: list[dict[str, Any]]) -> dict[str, Any]:
    import urllib.error
    import urllib.request

    key = os.environ.get("MISTRAL_API_KEY")
    if not key:
        return {"ran": False, "reason": "MISTRAL_API_KEY is not set"}
    probed = next(
        (
            tool
            for tool in tools
            if "$defs" in tool["parameters"]
            and any(
                "anyOf" in value or "default" in value
                for value in tool["parameters"].get("properties", {}).values()
            )
        ),
        None,
    )
    if probed is None:
        return {"ran": False, "reason": "no captured schema carries $defs, anyOf and default"}
    body = json.dumps(
        {
            "model": PROBE_MODEL,
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "reply with ok"}],
            "tools": [
                {
                    "type": "function",
                    "function": {
                        "name": probed["name"],
                        "description": "schema acceptance probe",
                        "parameters": probed["parameters"],
                    },
                }
            ],
        }
    ).encode()
    request = urllib.request.Request(
        PROBE_ENDPOINT,
        data=body,
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return {"ran": True, "accepted": True, "status": response.status, "tool": probed["name"]}
    except urllib.error.HTTPError as error:
        return {
            "ran": True,
            "accepted": False,
            "status": error.code,
            "tool": probed["name"],
            "detail": error.read().decode(errors="replace")[:500],
        }
    except urllib.error.URLError as error:
        return {"ran": False, "reason": f"endpoint unreachable: {error.reason}"}


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, default=DEFAULT_REFERENCE)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--python", type=Path, default=None)
    parser.add_argument(
        "--digest",
        type=Path,
        nargs="?",
        const=DEFAULT_DIGEST,
        default=None,
        help=(
            "also write the committed canonical digest, which the tests diff against when no "
            f"reference checkout is reachable (default {DEFAULT_DIGEST})"
        ),
    )
    parser.add_argument(
        "--fixtures",
        type=Path,
        nargs="?",
        const=DEFAULT_FIXTURES,
        default=None,
        help=(
            "also write the committed argument fixtures, which the Rust replay reads "
            f"unconditionally (default {DEFAULT_FIXTURES})"
        ),
    )
    parser.add_argument(
        "--gates",
        type=Path,
        nargs="?",
        const=DEFAULT_GATES,
        default=None,
        help=(
            "also write the committed filter-gate corpus, which the Rust replay reads "
            f"unconditionally (default {DEFAULT_GATES})"
        ),
    )
    parser.add_argument(
        "--quadrants",
        type=Path,
        nargs="?",
        const=DEFAULT_QUADRANTS,
        default=None,
        help=(
            "also write the committed rollout and runtime-gate quadrants, which the Rust "
            f"replay reads unconditionally (default {DEFAULT_QUADRANTS})"
        ),
    )
    add_commit_argument(parser)
    parser.add_argument(
        "--check",
        action="store_true",
        help=(
            "capture and compare against the committed artifacts instead of rewriting them; "
            "a difference exits non-zero, which is what proves a re-run with no change in "
            "between is byte-identical"
        ),
    )
    parser.add_argument(
        "--probe-endpoint",
        action="store_true",
        help="ask the live Mistral endpoint whether it accepts a reference-shaped schema",
    )
    return parser.parse_args()


def rendered(payload: dict[str, Any]) -> str:
    return json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


def check_committed(corpus: dict[str, Any], arguments: argparse.Namespace) -> int:
    targets = (
        ("digest", arguments.digest or DEFAULT_DIGEST, build_digest),
        ("fixtures", arguments.fixtures or DEFAULT_FIXTURES, build_fixtures),
        ("gates", arguments.gates or DEFAULT_GATES, build_gates),
        ("quadrants", arguments.quadrants or DEFAULT_QUADRANTS, build_quadrants),
    )
    differing = []
    for label, target, builder in targets:
        if not target.is_file():
            raise OracleError(f"no committed {label} at {target} to check against")
        if target.read_text(encoding="utf-8") != rendered(builder(corpus)):
            differing.append(f"{label} at {target}")
    if differing:
        raise OracleError("a fresh capture differs from " + ", ".join(differing))
    print(
        "the committed digest, fixtures, gates and quadrants match a fresh capture of "
        f"{len(corpus['tools'])} tools and {len(corpus['quadrants'])} quadrants"
    )
    return 0


def main() -> int:
    arguments = parse_arguments()
    try:
        commit, _ = reexecute_pinned(
            arguments.reference, arguments.expected_commit, override=arguments.python
        )
        reference = {"path": str(arguments.reference), "commit": commit}
        tools, extra = capture_tools()
        corpus = {
            "schemaVersion": SCHEMA_VERSION,
            "reference": reference,
            "platform": platform.system().lower(),
            "python": platform.python_version(),
            "conditions": extra["conditions"],
            "tools": tools,
            "managedTools": extra["managedTools"],
            "windowsTools": extra["windowsTools"],
            "fixtures": extra["fixtures"],
            "gates": extra["gates"],
            "quadrants": extra["quadrants"],
            "multiRejections": extra["multiRejections"],
        }
        if arguments.probe_endpoint:
            corpus["endpointProbe"] = probe_endpoint(tools)
        if arguments.check:
            return check_committed(corpus, arguments)
        output = arguments.output
        output.parent.mkdir(parents=True, exist_ok=True)
        staged = output.with_name(f"{output.name}.{os.getpid()}.tmp")
        staged.write_text(
            json.dumps(corpus, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
            encoding="utf-8",
            newline="",
        )
        os.replace(staged, output)
        if arguments.digest is not None:
            arguments.digest.parent.mkdir(parents=True, exist_ok=True)
            arguments.digest.write_text(
                rendered(build_digest(corpus)),
                encoding="utf-8",
                newline="",
            )
        if arguments.fixtures is not None:
            arguments.fixtures.parent.mkdir(parents=True, exist_ok=True)
            arguments.fixtures.write_text(
                rendered(build_fixtures(corpus)),
                encoding="utf-8",
                newline="",
            )
        if arguments.gates is not None:
            arguments.gates.parent.mkdir(parents=True, exist_ok=True)
            arguments.gates.write_text(
                rendered(build_gates(corpus)),
                encoding="utf-8",
                newline="",
            )
        if arguments.quadrants is not None:
            arguments.quadrants.parent.mkdir(parents=True, exist_ok=True)
            arguments.quadrants.write_text(
                rendered(build_quadrants(corpus)),
                encoding="utf-8",
                newline="",
            )
    except OracleError as error:
        print(f"tool-surface capture failed: {error}", file=sys.stderr)
        return 1
    print(
        f"captured {len(tools)} tools, {len(extra['managedTools'])} managed tools, "
        f"{len(extra['windowsTools'])} Windows tools and {len(extra['fixtures'])} fixtures "
        f"from {reference['commit'][:12]} into {output}"
    )
    if arguments.digest is not None:
        print(f"wrote the canonical digest to {arguments.digest}")
    if arguments.fixtures is not None:
        print(f"wrote the argument fixtures to {arguments.fixtures}")
    if arguments.gates is not None:
        print(f"wrote {len(extra['gates'])} filter gates to {arguments.gates}")
    if arguments.quadrants is not None:
        print(f"wrote {len(extra['quadrants'])} surface quadrants to {arguments.quadrants}")
    if probe := corpus.get("endpointProbe"):
        print(f"endpoint probe: {json.dumps(probe, sort_keys=True)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
