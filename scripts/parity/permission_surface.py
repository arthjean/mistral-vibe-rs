#!/usr/bin/env python3
"""Capture the permission vocabulary the pinned Python reference speaks.

The reference checkout is a read-only behavioral oracle. This script asks it
the questions whose answers are the contract EP-032 ports:

* which scopes ``PermissionScope`` and ``PathGrantScope`` declare, and under
  which wire values;
* which fields ``RequiredPermission`` carries, under which aliases, and which
  of them stay off the wire;
* what the arity table holds, entry by entry;
* what ``build_session_pattern`` and ``wildcard_match`` answer for a fixed case
  list, so the two functions are replayed rather than re-read;
* how a path grant is encoded and matched, what ``PermissionStore.covers``
  answers for a stored rule, and what the file-tool chain answers for a path
  outside the working directory and for an allowlist or denylist entry;
* which path scopes an approval offers, what each choice of scope grants and
  which choices are refused (``available_path_scopes``,
  ``approval_grant_permissions`` and ``scope_required_permissions``).

The corpus is committed, like the tool-configuration one: it records enum
values, field names, command names, integers and the answers to cases this
repository authored, all of which are observations. No reference-authored prose
is recorded, which is what ``NOTICE`` forbids shipping.

Usage::

    scripts/parity/permission_surface.py --reference /path/to/reference
    scripts/parity/permission_surface.py --interpreter /path/to/python

``VIBE_REFERENCE`` sets the checkout for machines that do not hold it at the
default path; ``--reference`` wins over it.

The wrapper re-executes itself with the reference interpreter, importing the
pinned commit extracted with ``git archive`` (``scripts/parity/reference.py``).
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
from typing import Any

from pin import DEFAULT_REFERENCE
from reference import INTERPRETER_VARIABLE, OracleError, reexecute_pinned
from reference import add_commit_argument

SCHEMA_VERSION = 6
DEFAULT_OUTPUT = Path("crates/vibe-core/tests/permission-surface/vocabulary.json")
SESSION_PATTERN_CASES: tuple[tuple[str, ...], ...] = (
    (),
    ("ls",),
    ("ls", "-la"),
    ("npm", "run", "build"),
    ("npm", "run"),
    ("npm",),
    ("git", "config", "user.name"),
    ("git", "status"),
    ("cargo", "run", "--release"),
    ("docker", "compose", "up", "-d"),
    ("kubectl", "rollout", "restart", "deployment/api"),
    ("aws", "s3", "ls", "s3://bucket"),
    ("rm", "-rf", "build"),
    ("uv", "run", "pytest"),
    ("yarn", "dlx", "prettier", "--write", "."),
    ("terraform", "workspace", "select", "prod"),
    ("openssl", "x509", "-in", "cert.pem"),
    ("unknown-binary", "--flag", "value"),
    ("./local-script.sh",),
    ("bun", "x", "vite", "build"),
)

WILDCARD_CASES: tuple[tuple[str, str], ...] = (
    ("npm run build", "npm run *"),
    ("npm run", "npm run *"),
    ("npm", "npm run *"),
    ("npm running", "npm run *"),
    ("git status", "git *"),
    ("git", "git *"),
    ("ls -la", "ls *"),
    ("ls", "ls *"),
    ("lsof", "ls *"),
    ("/workspace/plans/*", "/workspace/plans/*"),
    ("/workspace/plans/notes.md", "/workspace/plans/*"),
    ("/etc/*", "/workspace/plans/*"),
    (".env", "*"),
    ("anything at all", "*"),
    ("example.com", "example.com"),
    ("api.example.com", "example.com"),
    ("", "*"),
    ("", ""),
    ("find . -exec rm {} ;", "find . -exec rm {} ;"),
)


SENSITIVE_CASES: tuple[tuple[str, str], ...] = (
    ("**/.env", "/srv/app/.env"),
    ("**/.env.*", "/srv/app/.env.local"),
    (".env", "/srv/app/.env"),
    (".env", "/srv/app/.env.local"),
    ("secrets/*", "/srv/app/secrets/token.json"),
    ("secrets", "/srv/app/secrets"),
    ("/etc/*", "/etc/passwd"),
    ("/etc/*", "/etc/ssl/private/key.pem"),
    ("/srv/*/.env", "/srv/app/.env"),
    ("/srv/*/.env", "/srv/a/b/.env"),
    ("app/*/.env", "/srv/app/config/.env"),
    ("*.pem", "/srv/app/certs/server.pem"),
    ("*", "/srv/app/.env"),
    ("**/config/*.json", "/srv/app/config/db.json"),
    ("**/.env", "/.env"),
    ("*/.env", "/.env"),
    ("a/**/b", "/srv/a/x/b"),
    ("a/**/b", "/srv/a/x/y/b"),
    ("", "/srv/app/.env"),
    ("[", "/srv/app/.env"),
)

SENSITIVE_CHAIN_CASES: tuple[tuple[str, str], ...] = (
    ("**/.env", ".env"),
    (".env", "app/.env"),
    ("secrets/*", "app/secrets/token.json"),
    ("secrets/*", "app/secrets/nested/token.json"),
    ("*.pem", "app/certs/server.pem"),
    ("/etc/*", "app/.env"),
)


PATH_GRANT_ENCODING_CASES: tuple[tuple[str, str], ...] = (
    ("/srv/app/notes.txt", "exact"),
    ("/srv/app/", "directory_recursive"),
    ("/srv//app/./x/../y", "exact"),
    ("/srv/app/*.txt", "exact"),
    ("relative/./a/..", "exact"),
    ("", "exact"),
    ("..", "exact"),
    ("/..", "exact"),
    ("a/../../b", "exact"),
    ("//lead", "exact"),
    ("///triple", "exact"),
    ("C:\\Users\\Me\\File.txt", "exact"),
    ("c:/users/me", "directory_recursive"),
    ("\\\\server\\share\\X", "exact"),
    ("C:\\a\\..\\..\\b", "exact"),
    ("c:..\\x", "exact"),
    ("\\Windows\\..\\x", "exact"),
)

PATH_MATCH_CASES: tuple[tuple[str, str], ...] = (
    ("/srv/app/a.txt", "vibe-path:exact:/srv/app/a.txt"),
    ("/srv/app/b.txt", "vibe-path:exact:/srv/app/a.txt"),
    ("/srv/app/./a.txt", "vibe-path:exact:/srv/app/a.txt"),
    ("/srv/app/a.txt", "vibe-path:exact:/srv/app/./a.txt"),
    ("/srv/app/a.txt", "vibe-path:exact:/srv/app"),
    ("/srv/app", "vibe-path:directory_recursive:/srv/app"),
    ("/srv/app/x/y.txt", "vibe-path:directory_recursive:/srv/app"),
    ("/srv/application/y.txt", "vibe-path:directory_recursive:/srv/app"),
    ("/srv/app/x", "vibe-path:directory_recursive:/srv/app/"),
    ("/srv/app", "vibe-path:directory_recursive:/"),
    ("/srv", "vibe-path:directory_recursive:/srv/app"),
    ("/srv/app/x.txt", "vibe-path:exact:/srv/app/*.txt"),
    ("/srv/app/*.txt", "vibe-path:exact:/srv/app/*.txt"),
    ("/srv/app/a.txt", "vibe-path:EXACT:/srv/app/a.txt"),
    ("/srv/app/a.txt", "vibe-path:exact"),
    ("/srv/app/a.txt", "vibe-path:exact:"),
    ("/x", "vibe-path:directory_recursive:"),
    ("/srv/app/a.txt", "other:exact:/srv/app/a.txt"),
    ("/srv/app/a.txt", "/srv/app/*"),
    ("/srv/app/x/a.txt", "/srv/app/*"),
    ("/srv/app/a.txt", "/srv/*"),
    ("/srv/app/a.txt", "/srv/app/a.txt"),
    ("/srv/app/a.txt", "/srv/app/A.txt"),
    ("/srv/app/a.txt", "/srv/app/a.txt/"),
    ("/srv/app/./a.txt", "/srv/app/*"),
    ("/srv/a/a.txt", "/srv/**/a.txt"),
    ("/srv/a/b/a.txt", "/srv/**/a.txt"),
    ("/srv/a.txt", "/srv/**/a.txt"),
    ("/", "/"),
    ("/srv/app/a.txt", "*.txt"),
    ("/srv/app/a.txt", "app/*"),
    ("/srv/app/a.txt", "*/app/*"),
    ("/srv/app/a.txt", "*"),
    ("/srv/app/a.txt", ""),
    ("/srv/app/a.txt", "["),
    ("relative/a.txt", "relative/*"),
    ("relative/a.txt", "vibe-path:exact:relative/a.txt"),
    ("C:\\Work\\A.txt", "vibe-path:exact:c:/work/a.txt"),
    ("C:\\Work\\Sub\\A.txt", "vibe-path:directory_recursive:C:\\Work"),
    ("C:\\Workshop\\A.txt", "vibe-path:directory_recursive:C:\\Work"),
    ("C:\\Work\\A.txt", "C:\\Work\\*"),
    ("C:\\Work\\Sub\\A.txt", "C:\\Work\\*"),
    ("C:\\Work\\A.txt", "c:/work/*.TXT"),
    ("C:\\Work\\A.txt", "*.txt"),
    ("C:\\Work\\A.txt", "work\\*"),
    ("//srv/a", "//srv/*"),
    ("/srv/a", "vibe-path:exact://srv/a"),
)

COVERS_CASES: tuple[tuple[str, str, str, str, bool], ...] = (
    ("outside_directory", "vibe-path:exact:/srv/app/a.txt", "outside_directory", "/srv/app/a.txt", False),
    ("outside_directory", "vibe-path:exact:/srv/app/a.txt", "outside_directory", "/srv/app/b.txt", False),
    ("outside_directory", "vibe-path:exact:/srv/app/a.txt", "outside_directory", "/srv/app/a.txt", True),
    ("outside_directory", "vibe-path:directory_recursive:/srv/app", "outside_directory", "/srv/app/x/y.txt", False),
    ("outside_directory", "vibe-path:directory_recursive:/srv/app", "outside_directory", "/srv/application/y.txt", False),
    ("outside_directory", "/srv/app/*", "outside_directory", "/srv/app/x", False),
    ("outside_directory", "/srv/app/*", "outside_directory", "/srv/app/x/y", False),
    ("outside_directory", "/srv/app/*", "outside_directory", "/srv/app/*", False),
    ("outside_directory", "vibe-path:exact:/srv/app/a.txt", "command_pattern", "/srv/app/a.txt", False),
    ("command_pattern", "npm run *", "command_pattern", "npm run build", False),
    ("command_pattern", "git log *", "command_pattern", "git log *", True),
    ("command_pattern", "git log *", "command_pattern", "git log -p", True),
    ("command_pattern", "git log *", "command_pattern", "git log -p", False),
    ("file_pattern", "/srv/app/[.]env", "file_pattern", "/srv/app/.env", False),
)

LIST_CHAIN_CASES: tuple[tuple[str, str, str], ...] = (
    ("allowlist", "{workdir}/notes/*", "notes/a.txt"),
    ("allowlist", "{workdir}/notes/*", "notes/sub/a.txt"),
    ("denylist", "{workdir}/notes/*", "notes/sub/a.txt"),
    ("allowlist", "vibe-path:exact:{workdir}/notes/a.txt", "notes/a.txt"),
    ("allowlist", "vibe-path:exact:{workdir}/notes/a.txt", "notes/b.txt"),
    ("allowlist", "vibe-path:directory_recursive:{workdir}/notes", "notes/sub/a.txt"),
    ("allowlist", "vibe-path:directory_recursive:{workdir}/no", "notes/a.txt"),
    ("denylist", "vibe-path:exact:{workdir}/notes/a.txt", "notes/a.txt"),
    ("allowlist", "*.txt", "notes/a.txt"),
    ("allowlist", "notes/*", "notes/a.txt"),
    ("allowlist", "vibe-path:exact:{outside}/secret.txt", "{outside}/secret.txt"),
    ("allowlist", "vibe-path:exact:{outside}/secret.txt", "{outside}/other.txt"),
)

PATH_SCOPE_CASES: tuple[tuple[tuple[str, str, str | None], ...], ...] = (
    (),
    (("command_pattern", "git status", None),),
    (("outside_directory", "/srv/notes.txt", None),),
    (("outside_directory", "/srv/app", "/srv/app"),),
    (("outside_directory", "/srv/app/", "/srv/app"),),
    (("outside_directory", "/srv/./app/../app", "/srv/app"),),
    (("outside_directory", "/srv/app", "/srv"),),
    (("outside_directory", "/srv/app", "/srv/app"), ("outside_directory", "/srv/notes.txt", None)),
    (("outside_directory", "/srv/app", "/srv/app"), ("outside_directory", "/opt/data", "/opt/data")),
    (("command_pattern", "cat", None), ("outside_directory", "/srv/app", "/srv/app")),
    (("file_pattern", "/srv/app/.env", None), ("outside_directory", "/srv/app", "/srv/app")),
    (("outside_directory", "C:\\Work\\Dir", "c:/work/dir"),),
    (("outside_directory", "C:\\Work\\File.txt", None),),
)

PATH_SCOPE_SELECTIONS: tuple[str | None, ...] = (None, "exact", "directory_recursive")


OUTSIDE_TARGETS: tuple[str, ...] = ("missing-file", "file", "directory")


def capture_vocabulary() -> dict[str, Any]:
    from vibe.permissions import PathGrantScope, PermissionScope, RequiredPermission

    scopes = [str(member.value) for member in PermissionScope]
    if not scopes:
        raise OracleError("the reference declares no permission scope")
    path_grant_scopes = [str(member.value) for member in PathGrantScope]
    fields = [
        {
            "name": name,
            "alias": field.alias or name,
            "required": field.is_required(),
            "excluded": bool(field.exclude),
        }
        for name, field in RequiredPermission.model_fields.items()
    ]
    configuration = RequiredPermission.model_config
    return {
        "scopes": scopes,
        "pathGrantScopes": path_grant_scopes,
        "requirement": {
            "fields": fields,
            "forbidsExtra": configuration.get("extra") == "forbid",
        },
    }


def capture_arity() -> dict[str, int]:
    from vibe.core.tools.arity import ARITY

    if not ARITY:
        raise OracleError("the reference arity table is empty")
    return {prefix: int(ARITY[prefix]) for prefix in sorted(ARITY)}


def capture_session_patterns() -> list[dict[str, Any]]:
    from vibe.core.tools.arity import build_session_pattern

    return [
        {"tokens": list(tokens), "pattern": build_session_pattern(list(tokens))}
        for tokens in SESSION_PATTERN_CASES
    ]


def capture_wildcard_matches() -> list[dict[str, Any]]:
    from vibe.core.tools.permissions import wildcard_match

    return [
        {"text": text, "pattern": pattern, "matches": bool(wildcard_match(text, pattern))}
        for text, pattern in WILDCARD_CASES
    ]


def capture_file_tool_labels() -> dict[str, Any]:
    import glob
    import tempfile

    from vibe.core.tools.base import ToolPermission
    from vibe.core.tools.utils import resolve_file_tool_permission
    from vibe.core.workspace import Workspace

    with tempfile.TemporaryDirectory() as workdir:
        root = str(Path(workdir).resolve())
        sensitive = resolve_file_tool_permission(
            ".env",
            tool_name="read_file",
            allowlist=[],
            denylist=[],
            config_permission=ToolPermission.ALWAYS,
            sensitive_patterns=["**/.env"],
            workspace=Workspace.for_session(Path(workdir)),
            scratchpad_dir=Path(workdir) / "scratchpad",
        )
        if sensitive is None:
            raise OracleError("the reference file-tool chain produced no context")
        sensitive_required = sensitive.required_permissions[0]
        outside_cases = []
        for target in OUTSIDE_TARGETS:
            with tempfile.TemporaryDirectory() as outside:
                outside_root = str(Path(outside).resolve())
                path = Path(outside) / {
                    "missing-file": "secret.txt",
                    "file": "present.txt",
                    "directory": "folder",
                }[target]
                if target == "file":
                    path.write_text("secret", encoding="utf-8", newline="")
                elif target == "directory":
                    path.mkdir()
                escaping = resolve_file_tool_permission(
                    str(path),
                    tool_name="read_file",
                    allowlist=[],
                    denylist=[],
                    config_permission=ToolPermission.ALWAYS,
                    sensitive_patterns=[],
                    workspace=Workspace.for_session(Path(workdir)),
                    scratchpad_dir=Path(workdir) / "scratchpad",
                )
                if escaping is None:
                    raise OracleError("the reference file-tool chain produced no context")
                required = escaping.required_permissions[0]
                outside_cases.append(
                    {
                        "target": target,
                        "permission": str(escaping.permission.value),
                        "scope": str(required.scope.value),
                        "invocationPattern": required.invocation_pattern.replace(
                            outside_root, "<outside>"
                        ),
                        "sessionPattern": required.session_pattern.replace(
                            outside_root, "<outside>"
                        ),
                        "label": required.label.replace(outside_root, "<outside>"),
                        "pathScopeRoot": None
                        if required.path_scope_root is None
                        else required.path_scope_root.replace(outside_root, "<outside>"),
                    }
                )
        return {
            "sensitiveScope": str(sensitive_required.scope.value),
            "sensitiveInvocationPattern": sensitive_required.invocation_pattern.replace(
                root, "<workdir>"
            ),
            "sensitiveSessionPattern": sensitive_required.session_pattern.replace(
                glob.escape(root), "<workdir>"
            ),
            "sensitiveLabel": sensitive_required.label.replace("read_file", "<tool>"),
            "permission": str(sensitive.permission.value),
            "outside": outside_cases,
        }


def capture_sensitive_matches() -> list[dict[str, Any]]:
    import fnmatch

    from vibe.core.tools.utils import matches_sensitive_pattern
    from vibe.permissions import path_pattern_matches

    captured: list[dict[str, Any]] = []
    for pattern, path in SENSITIVE_CASES:
        entry: dict[str, Any] = {"pattern": pattern, "path": path}
        try:
            entry["sensitiveMatches"] = bool(matches_sensitive_pattern(path, [pattern]))
        except Exception as error:  # noqa: BLE001
            entry["sensitiveMatches"] = None
            entry["sensitiveRaises"] = type(error).__name__
        entry["allowMatches"] = bool(path_pattern_matches(path, pattern))
        entry["denyMatches"] = bool(fnmatch.fnmatch(path, pattern))
        captured.append(entry)
    return captured


def capture_sensitive_chain() -> list[dict[str, Any]]:
    import tempfile

    from vibe.core.tools.base import ToolPermission
    from vibe.core.tools.utils import resolve_file_tool_permission
    from vibe.core.workspace import Workspace

    captured: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory() as workdir:
        for pattern, path in SENSITIVE_CHAIN_CASES:
            context = resolve_file_tool_permission(
                path,
                tool_name="read_file",
                allowlist=[],
                denylist=[],
                config_permission=ToolPermission.ALWAYS,
                sensitive_patterns=[pattern],
                workspace=Workspace.for_session(Path(workdir)),
                scratchpad_dir=Path(workdir) / "scratchpad",
            )
            scopes = (
                [
                    str(required.scope.value)
                    for required in context.required_permissions
                ]
                if context is not None
                else []
            )
            captured.append(
                {
                    "pattern": pattern,
                    "path": path,
                    "permission": str(context.permission.value)
                    if context is not None
                    else None,
                    "scopes": scopes,
                }
            )
    return captured


def capture_path_grants() -> dict[str, Any]:
    from vibe.permissions import PathGrantScope, path_grant_pattern, path_pattern_matches

    return {
        "encodings": [
            {
                "path": path,
                "scope": scope,
                "pattern": path_grant_pattern(path, PathGrantScope(scope)),
            }
            for path, scope in PATH_GRANT_ENCODING_CASES
        ],
        "matches": [
            {"path": path, "pattern": pattern, "matches": bool(path_pattern_matches(path, pattern))}
            for path, pattern in PATH_MATCH_CASES
        ],
    }


def capture_covers() -> list[dict[str, Any]]:
    from vibe.core.tools.models import ApprovedRule
    from vibe.core.tools.permissions import PermissionStore
    from vibe.permissions import PermissionScope, RequiredPermission

    captured: list[dict[str, Any]] = []
    for rule_scope, rule_pattern, scope, invocation, literal in COVERS_CASES:
        store = PermissionStore()
        store.add_rule(
            ApprovedRule(
                tool_name="read_file",
                scope=PermissionScope(rule_scope),
                session_pattern=rule_pattern,
            )
        )
        requirement = RequiredPermission(
            scope=PermissionScope(scope),
            invocation_pattern=invocation,
            session_pattern=invocation,
            label=invocation,
            literal=literal,
        )
        captured.append(
            {
                "ruleScope": rule_scope,
                "rulePattern": rule_pattern,
                "scope": scope,
                "invocationPattern": invocation,
                "literal": literal,
                "covers": bool(store.covers("read_file", requirement)),
            }
        )
    return captured


def capture_list_chain() -> list[dict[str, Any]]:
    import tempfile

    from vibe.core.tools.base import ToolPermission
    from vibe.core.tools.utils import resolve_file_tool_permission
    from vibe.core.workspace import Workspace

    captured: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory() as workdir, tempfile.TemporaryDirectory() as outside:
        roots = {
            "workdir": str(Path(workdir).resolve()),
            "outside": str(Path(outside).resolve()),
        }
        for kind, pattern, path in LIST_CHAIN_CASES:
            entry = pattern.format(**roots)
            context = resolve_file_tool_permission(
                path.format(**roots),
                tool_name="read_file",
                allowlist=[entry] if kind == "allowlist" else [],
                denylist=[entry] if kind == "denylist" else [],
                config_permission=ToolPermission.ASK,
                sensitive_patterns=[],
                workspace=Workspace.for_session(Path(workdir)),
                scratchpad_dir=Path(workdir) / "scratchpad",
            )
            captured.append(
                {
                    "list": kind,
                    "pattern": pattern,
                    "path": path,
                    "permission": None
                    if context is None
                    else str(context.permission.value),
                    "scopes": []
                    if context is None
                    else [
                        str(required.scope.value)
                        for required in context.required_permissions
                    ],
                }
            )
    return captured


def capture_path_scopes() -> list[dict[str, Any]]:
    from types import SimpleNamespace

    from vibe.app_server._approval_permissions import (
        approval_grant_permissions,
        available_path_scopes,
    )
    from vibe.app_server.models import ApprovalDecision, ApprovalDecisionType
    from vibe.permissions import (
        PathGrantScope,
        PermissionScope,
        RequiredPermission,
        path_grant_pattern,
        scope_required_permissions,
    )

    captured: list[dict[str, Any]] = []
    for case in PATH_SCOPE_CASES:
        requirements = [
            RequiredPermission(
                scope=PermissionScope(scope),
                invocation_pattern=invocation,
                session_pattern=path_grant_pattern(invocation, PathGrantScope.EXACT)
                if scope == "outside_directory"
                else invocation,
                label=invocation,
                path_scope_root=root,
            )
            for scope, invocation, root in case
        ]
        offered = available_path_scopes(requirements)
        detail = SimpleNamespace(
            required_permissions=requirements, path_scope_choices=offered
        )
        choices: list[dict[str, Any]] = []
        for selected in PATH_SCOPE_SELECTIONS:
            decision = ApprovalDecision(
                type=ApprovalDecisionType.APPROVE_FOR_SESSION,
                path_scope=None if selected is None else PathGrantScope(selected),
            )
            try:
                granted = approval_grant_permissions(detail, decision)
            except ValueError:
                choices.append(
                    {
                        "selected": selected,
                        "granted": None,
                        "refusal": "withoutPaths" if not offered else "notOffered",
                    }
                )
                continue
            choices.append(
                {
                    "selected": selected,
                    "granted": [permission.session_pattern for permission in granted],
                    "refusal": None,
                }
            )
        captured.append(
            {
                "requirements": [
                    {"scope": scope, "invocationPattern": invocation, "pathScopeRoot": root}
                    for scope, invocation, root in case
                ],
                "offered": [str(scope.value) for scope in offered],
                "scoped": {
                    str(scope.value): [
                        permission.session_pattern
                        for permission in scope_required_permissions(requirements, scope)
                    ]
                    for scope in PathGrantScope
                },
                "choices": choices,
            }
        )
    return captured


def build_corpus(commit: str) -> dict[str, Any]:
    pin = {"commit": commit}
    vocabulary = capture_vocabulary()
    arity = capture_arity()
    return {
        "schemaVersion": SCHEMA_VERSION,
        "reference": pin,
        "note": (
            "Captured from the pinned reference by "
            "scripts/parity/permission_surface.py. Scope values, requirement "
            "field names, command names, arities and the answers to cases this "
            "repository authored, path grant encodings and verdicts, and the "
            "path scopes an approval offers and grants are observations; no "
            "reference-authored "
            "description text is recorded here."
        ),
        "counts": {
            "scopes": len(vocabulary["scopes"]),
            "arityEntries": len(arity),
            "sessionPatternCases": len(SESSION_PATTERN_CASES),
            "wildcardCases": len(WILDCARD_CASES),
            "sensitiveCases": len(SENSITIVE_CASES),
            "sensitiveChainCases": len(SENSITIVE_CHAIN_CASES),
            "pathGrantEncodingCases": len(PATH_GRANT_ENCODING_CASES),
            "pathMatchCases": len(PATH_MATCH_CASES),
            "coversCases": len(COVERS_CASES),
            "listChainCases": len(LIST_CHAIN_CASES),
            "outsideTargets": len(OUTSIDE_TARGETS),
            "pathScopeCases": len(PATH_SCOPE_CASES),
        },
        "scopes": vocabulary["scopes"],
        "pathGrantScopes": vocabulary["pathGrantScopes"],
        "requirement": vocabulary["requirement"],
        "arity": arity,
        "sessionPatterns": capture_session_patterns(),
        "wildcardMatches": capture_wildcard_matches(),
        "fileToolChain": capture_file_tool_labels(),
        "sensitiveMatches": capture_sensitive_matches(),
        "sensitiveChain": capture_sensitive_chain(),
        "pathGrants": capture_path_grants(),
        "covers": capture_covers(),
        "listChain": capture_list_chain(),
        "pathScopes": capture_path_scopes(),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, default=DEFAULT_REFERENCE)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument(
        "--interpreter",
        type=Path,
        default=None,
        help="Python that can import `vibe`; also read from " + INTERPRETER_VARIABLE,
    )
    add_commit_argument(parser)
    arguments = parser.parse_args()

    try:
        commit, _ = reexecute_pinned(
            arguments.reference,
            arguments.expected_commit,
            override=arguments.interpreter,
        )
        corpus = build_corpus(commit)
    except OracleError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    arguments.output.parent.mkdir(parents=True, exist_ok=True)
    arguments.output.write_text(
        json.dumps(corpus, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline=""
    )
    counts = corpus["counts"]
    print(
        f"wrote {arguments.output} "
        f"({counts['scopes']} scopes, {counts['arityEntries']} arity entries, "
        f"{counts['sessionPatternCases']} session-pattern cases, "
        f"{counts['wildcardCases']} wildcard cases, "
        f"{counts['sensitiveCases']} sensitive-pattern cases, "
        f"{counts['sensitiveChainCases']} chain cases, "
        f"{counts['pathGrantEncodingCases']} grant encodings, "
        f"{counts['pathMatchCases']} path matches, "
        f"{counts['coversCases']} covers cases, "
        f"{counts['listChainCases']} list chain cases, "
        f"{counts['pathScopeCases']} path scope cases)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
