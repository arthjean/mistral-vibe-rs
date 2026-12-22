from __future__ import annotations

import copy
from pathlib import Path
import queue
import re
import time
from typing import Any
import uuid

import blackbox
import host_env
from reference import OracleError
import stand_in


QUIET_SECONDS = 0.5
TURN_TIMEOUT = 30.0

ID_KEYS = {
    "id",
    "sessionId",
    "rootSessionId",
    "parentSessionId",
    "turnId",
    "entryId",
    "relatedEntryId",
    "activeTurnId",
    "toolCallId",
    "callbackId",
    "queueItemId",
}
TIME_KEYS = {"createdAt", "updatedAt", "bumpedAt", "pinnedAt", "emittedAt", "startedAt", "completedAt"}
COUNTER_KEYS = {"eventId", "lastEventId"}
DURATION_KEYS = {"durationMs", "latency_ms"}

UUID = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
    r"|\b[a-z][a-z_]*-[0-9a-f]{32}\b"
)


def commuted(operations: list[Any]) -> list[Any]:
    paths = [item["path"] for item in operations if isinstance(item, dict) and isinstance(item.get("path"), str)]
    if len(paths) != len(operations) or len(set(paths)) != len(paths):
        return operations
    nested = any(
        other != path and other.startswith(path.rstrip("/") + "/")
        for path in paths
        for other in paths
    )
    return operations if nested else sorted(operations, key=lambda item: item["path"])


CLOCK_KEYS = {"updatedAt", "createdAt", "bumpedAt"}


def without_clock(message: dict[str, Any]) -> dict[str, Any] | None:
    params = message.get("params") or {}
    patch = params.get("patch")
    if not isinstance(patch, list):
        return message
    kept = [
        item
        for item in patch
        if not (isinstance(item, dict) and str(item.get("path", "")).rsplit("/", 1)[-1] in CLOCK_KEYS)
    ]
    if patch and not kept:
        return None
    return {**message, "params": {**params, "patch": kept}}


def conversation(messages: list[Any]) -> list[dict[str, Any]]:
    turns: list[dict[str, Any]] = []
    for message in messages:
        if not isinstance(message, dict):
            continue
        role = message.get("role")
        if role == "system":
            continue
        content = message.get("content")
        if isinstance(content, list):
            content = "".join(
                part.get("text", "") for part in content if isinstance(part, dict)
            )
        entry: dict[str, Any] = {"role": role}
        if role in {"user", "assistant"}:
            entry["content"] = content or ""
        if message.get("tool_calls"):
            entry["toolCalls"] = [
                call.get("function", {}).get("name") for call in message["tool_calls"]
            ]
        turns.append(entry)
    return turns


class Server(blackbox.Agent):
    def wait_for(self, predicate: Any, timeout: float = TURN_TIMEOUT) -> list[dict[str, Any]]:
        messages: list[dict[str, Any]] = []
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise OracleError("the server never settled the turn")
            try:
                message = self.inbox.get(timeout=remaining)
            except queue.Empty:
                raise OracleError("the server never settled the turn") from None
            if message is None:
                raise OracleError("the server exited during a turn")
            messages.append(message)
            if predicate(message):
                return messages


class Session:
    client_ids = False

    def __init__(self, root: Path) -> None:
        self.world = blackbox.World(root)
        self.sessions: list[str] = []
        self.users: list[str] = []
        self.assistants: list[str] = []

    def learn(self, message: dict[str, Any]) -> None:
        result = message.get("result")
        if isinstance(result, dict):
            state = result.get("state")
            if isinstance(state, dict):
                session = state.get("session")
                if isinstance(session, dict) and isinstance(session.get("id"), str):
                    if session["id"] not in self.sessions:
                        self.sessions.append(session["id"])
        if message.get("method") == "history/entryAdded":
            entry = (message.get("params") or {}).get("entry") or {}
            if entry.get("type") == "message" and not (
                self.client_ids and entry.get("role") == "user"
            ):
                table = self.users if entry.get("role") == "user" else self.assistants
                if entry.get("id") not in table:
                    table.append(entry["id"])

    def turn_params(self, dialect: str, session_id: str, text: str) -> dict[str, Any]:
        params = render_turn(dialect, session_id, text)
        if self.client_ids:
            message_id = str(uuid.uuid4())
            params["clientUserMessageId"] = message_id
            self.users.append(message_id)
        return params

    def substitute(self, value: Any) -> Any:
        if isinstance(value, dict):
            return {key: self.substitute(item) for key, item in value.items()}
        if isinstance(value, list):
            return [self.substitute(item) for item in value]
        if not isinstance(value, str):
            return value
        text = value.replace("$WS", str(self.world.workspace)).replace(
            "$ROOT", str(self.world.root)
        )
        for prefix, table in (("$S", self.sessions), ("$U", self.users), ("$A", self.assistants)):
            for index in range(len(table), 0, -1):
                text = text.replace(f"{prefix}{index}", table[index - 1])
        return text


def render_start(dialect: str, workspace: Path, agent: str) -> dict[str, Any]:
    del dialect
    return {"agentConfig": {"cwd": str(workspace), "agent": agent}}


def render_turn(dialect: str, session_id: str, text: str) -> dict[str, Any]:
    del dialect
    return {"sessionId": session_id, "message": [{"type": "text", "text": text}]}


def settles(session_id_holder: dict[str, str]) -> Any:
    def predicate(message: dict[str, Any]) -> bool:
        return message.get("method") in {"turn/completed", "turn/failed", "turn/interrupted"}

    return predicate


def base_config(backend: stand_in.Backend, extra: str) -> str:
    return blackbox.base_config(backend) + extra


def run_scenario(
    scenario: dict[str, Any],
    command: list[str],
    dialect: str,
    quiet: float,
    session_factory: Any = None,
) -> dict[str, Any]:
    backend = stand_in.Backend()
    with host_env.scratch_root("vibe-rewind-oracle-") as root:
        session = (session_factory or Session)(root)
        world = session.world
        try:
            backend.responses = session.substitute(copy.deepcopy(scenario.get("backend", [])))
            (world.vibe_home / "config.toml").write_text(
                base_config(backend, scenario.get("config", "")), encoding="utf-8", newline=""
            )
            blackbox.write_tree(world.workspace, scenario.get("files", {}))
            env = host_env.isolated(
                world.home,
                world.vibe_home,
                MISTRAL_API_KEY="oracle-key",
                VIBE_API_BASE=f"{backend.base}/v1/chat/completions",
            )
            server = Server(command, env, world.workspace, {}, world)
            steps: list[dict[str, Any]] = []
            try:
                run_steps(scenario, server, session, backend, steps, dialect, quiet)
            except OracleError as error:
                steps.append({"failure": str(error)})
            finally:
                server.stop()
            return {
                "steps": steps,
                "sessions": session.sessions,
                "conversations": [conversation(body.get("messages", [])) for body in backend.bodies],
                "bodies": backend.bodies,
                "paths": {
                    "workspace": str(world.workspace),
                    "vibeHome": str(world.vibe_home),
                    "home": str(world.home),
                    "root": str(root),
                    "bin": str(Path(command[0]).parent),
                    "backend": backend.base,
                },
            }
        finally:
            backend.close()


def watched_file(path: Path) -> Any:
    if not path.is_file():
        return None
    data = path.read_bytes()
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return {"hex": data.hex()}


def run_steps(
    scenario: dict[str, Any],
    server: Server,
    session: Session,
    backend: stand_in.Backend,
    steps: list[dict[str, Any]],
    dialect: str,
    quiet: float,
) -> None:
    world = session.world
    identifier = 1
    server.send({"jsonrpc": "2.0", "id": identifier, "method": "initialize",
                 "params": {"clientInfo": {"name": "rewind-oracle", "version": "0"}}})
    server.collect(identifier, quiet)
    server.send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
    for step in scenario["steps"]:
        identifier += 1
        if "start" in step:
            params = render_start(dialect, world.workspace, step["start"].get("agent", "auto-approve"))
            server.send({"jsonrpc": "2.0", "id": identifier, "method": "session/start", "params": params})
            for message in server.collect(identifier, quiet):
                session.learn(message)
            continue
        if "turn" in step:
            target = session.substitute(step.get("session", "$S1"))
            server.send({"jsonrpc": "2.0", "id": identifier, "method": "turn/start",
                         "params": session.turn_params(dialect, target, step["turn"])})
            if step.get("background"):
                time.sleep(step.get("settle", 0.5))
                for message in server.collect(None, quiet):
                    session.learn(message)
                continue
            for message in server.wait_for(settles({})):
                session.learn(message)
            for message in server.collect(None, quiet):
                session.learn(message)
            continue
        if "await" in step:
            for message in server.wait_for(settles({})):
                session.learn(message)
            for message in server.collect(None, quiet):
                session.learn(message)
            continue
        if "write" in step:
            blackbox.write_tree(world.workspace, step["write"])
            continue
        if "writeBytes" in step:
            for name, data in step["writeBytes"].items():
                target = world.workspace / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(bytes.fromhex(data))
            continue
        if "symlink" in step:
            for name, target in step["symlink"].items():
                (world.workspace / name).symlink_to(target)
            continue
        if "remove" in step:
            for name in step["remove"]:
                target = world.workspace / name
                if target.is_dir():
                    host_env.remove_tree(target)
                elif target.exists():
                    target.unlink()
            continue
        if "files" in step:
            steps.append({"files": {
                name: watched_file(world.workspace / name) for name in step["files"]
            }})
            continue
        if "context" in step:
            with backend.lock:
                latest = conversation(backend.bodies[-1].get("messages", [])) if backend.bodies else []
            steps.append({"context": latest})
            continue
        request = session.substitute(step["send"])
        server.send({"jsonrpc": "2.0", "id": identifier, **request})
        observed = server.collect(identifier, quiet)
        for message in observed:
            session.learn(message)
        response = next(
            (m for m in observed if "method" not in m and m.get("id") == identifier), None
        )
        notifications = [m.get("method") for m in observed if "method" in m and "id" not in m]
        steps.append({
            "method": request["method"],
            "response": {k: v for k, v in (response or {}).items() if k != "jsonrpc"},
            "notifications": notifications,
        })


class Normalizer(blackbox.Normalizer):
    time_keys = TIME_KEYS

    def __init__(self, *arguments: Any, **keywords: Any) -> None:
        super().__init__(*arguments, **keywords)
        self.counters: set[int] = set()

    def counter(self, value: int) -> int:
        if not value:
            return 0
        self.counters.add(value)
        return sorted(self.counters).index(value) + 1

    def value(self, value: Any, key: str | None = None) -> Any:
        if key in COUNTER_KEYS and isinstance(value, int) and not isinstance(value, bool):
            return self.counter(value)
        if key in DURATION_KEYS and isinstance(value, int | float):
            return "<duration>"
        if key in self.time_keys:
            return blackbox.time_token(value)
        if key in ID_KEYS and isinstance(value, str) and value:
            return self.identity(value)
        if isinstance(value, str) and key not in ID_KEYS:
            value = UUID.sub(lambda match: self.identity(match.group(0)), value)
        return super().value(value, key)

    def collect_ids(self, value: Any, key: str | None = None) -> None:
        if isinstance(value, dict):
            for name, item in sorted(value.items()):
                self.collect_ids(item, name)
        elif isinstance(value, list):
            for item in value:
                self.collect_ids(item)
        elif isinstance(value, int) and not isinstance(value, bool):
            if key in COUNTER_KEYS and value:
                self.counters.add(value)
        elif isinstance(value, str) and value:
            if key in ID_KEYS:
                self.identity(value)
            else:
                for match in UUID.finditer(value):
                    self.identity(match.group(0))


def call(name: str, arguments: dict[str, Any], identifier: str) -> dict[str, Any]:
    return {"id": identifier, "name": name, "arguments": arguments}


def rewind(entry: str, session: str = "$S1", **options: Any) -> dict[str, Any]:
    return {"send": {"method": "session/rewind", "params": {"sessionId": session, "entryId": entry, **options}}}
