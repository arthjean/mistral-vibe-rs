from __future__ import annotations

import csv
import hashlib
import io
import json
from pathlib import Path
import re
import struct
import tokenize
import tomllib
from typing import Any, Iterable, Iterator

WIDTH = 8

LIMIT = 4 * 1024 * 1024

LICENSING = Path(__file__).resolve().parents[2] / "crates" / "vibe-core" / "tests" / "licensing"

_ESCAPE = re.compile(r"\\[nrt]")
_WORD = re.compile(r"[A-Za-z0-9]+")
_PREFIX = re.compile(r"^[rRbBuUfFtT]{0,2}")

_SKIPPED = {".git", ".venv", "node_modules", "target", "__pycache__", "dist", "build"}

THIRD_PARTY_SOURCES = frozenset({"registry", "git", "url"})

THIRD_PARTY_SUFFIXES = frozenset({".py", ".pyi"})

LAYER_SCHEMA = 1


class ShingleError(RuntimeError):
    pass


def words(text: str) -> list[str]:
    return [word.lower() for word in _WORD.findall(_ESCAPE.sub(" ", text))]


def digest(shingle: Iterable[str]) -> int:
    return int.from_bytes(hashlib.sha256(" ".join(shingle).encode("utf-8")).digest()[:8], "big")


def shingles(unit: list[str]) -> Iterator[int]:
    for start in range(len(unit) - WIDTH + 1):
        yield digest(unit[start : start + WIDTH])


def _offsets(source: str) -> list[int]:
    starts = [0]
    for line in source.splitlines(keepends=True):
        starts.append(starts[-1] + len(line))
    return starts


def python_units(source: str) -> list[str]:
    starts = _offsets(source)

    def position(row: int, column: int) -> int:
        return starts[row - 1] + column

    units: list[str] = []
    current: list[str] = []
    kind: str | None = None
    fstring_depth = 0
    fstring_start = 0
    neutral = {tokenize.NL, tokenize.NEWLINE, tokenize.INDENT, tokenize.DEDENT}
    fstring_start_type = getattr(tokenize, "FSTRING_START", None)
    fstring_end_type = getattr(tokenize, "FSTRING_END", None)
    tstring_start_type = getattr(tokenize, "TSTRING_START", None)
    tstring_end_type = getattr(tokenize, "TSTRING_END", None)
    opening = {value for value in (fstring_start_type, tstring_start_type) if value is not None}
    closing = {value for value in (fstring_end_type, tstring_end_type) if value is not None}

    def flush() -> None:
        nonlocal current, kind
        if current:
            units.append(" ".join(current))
        current = []
        kind = None

    def add(text: str, token_kind: str) -> None:
        nonlocal kind
        if kind != token_kind:
            flush()
            kind = token_kind
        current.append(text)

    try:
        for token in tokenize.generate_tokens(io.StringIO(source).readline):
            if token.type in opening:
                if fstring_depth == 0:
                    fstring_start = position(*token.start)
                fstring_depth += 1
                continue
            if token.type in closing:
                fstring_depth -= 1
                if fstring_depth == 0:
                    raw = source[fstring_start : position(*token.end)]
                    add(_PREFIX.sub("", raw), "string")
                continue
            if fstring_depth:
                continue
            if token.type == tokenize.COMMENT:
                add(token.string, "comment")
            elif token.type == tokenize.STRING:
                add(_PREFIX.sub("", token.string), "string")
            elif token.type in neutral:
                continue
            else:
                flush()
    except (tokenize.TokenError, SyntaxError, IndentationError) as error:
        raise ShingleError(f"cannot tokenize: {error}") from error
    flush()
    return units


def rust_units(source: str) -> list[str]:
    units: list[str] = []
    comment: list[str] = []
    index = 0
    length = len(source)

    def flush() -> None:
        if comment:
            units.append(" ".join(comment))
            comment.clear()

    while index < length:
        character = source[index]
        if source.startswith("//", index):
            end = source.find("\n", index)
            end = length if end < 0 else end
            comment.append(source[index:end])
            index = end
            continue
        if source.startswith("/*", index):
            depth = 0
            cursor = index
            while cursor < length:
                if source.startswith("/*", cursor):
                    depth += 1
                    cursor += 2
                elif source.startswith("*/", cursor):
                    depth -= 1
                    cursor += 2
                    if depth == 0:
                        break
                else:
                    cursor += 1
            comment.append(source[index:cursor])
            index = cursor
            continue
        if character.isspace():
            index += 1
            continue
        raw = re.match(r'(?:b|c)?r(#*)"', source[index : index + 260])
        if raw and (index == 0 or not (source[index - 1].isalnum() or source[index - 1] == "_")):
            flush()
            terminator = '"' + raw.group(1)
            begin = index + raw.end()
            end = source.find(terminator, begin)
            end = length if end < 0 else end
            units.append(source[begin:end])
            index = end + len(terminator)
            continue
        if character == '"' or (
            character in "bc"
            and source.startswith('"', index + 1)
            and (index == 0 or not (source[index - 1].isalnum() or source[index - 1] == "_"))
        ):
            flush()
            begin = index + (1 if character == '"' else 2)
            cursor = begin
            while cursor < length and source[cursor] != '"':
                cursor += 2 if source[cursor] == "\\" else 1
            units.append(source[begin:cursor])
            index = cursor + 1
            continue
        if character == "'":
            literal = re.match(r"'(?:\\(?:u\{[0-9A-Fa-f]+\}|x[0-9A-Fa-f]{2}|.)|[^\\'])'", source[index : index + 16])
            index += literal.end() if literal else 1
            flush()
            continue
        flush()
        index += 1
    flush()
    return units


def units(path: Path) -> list[str]:
    source = path.read_text(encoding="utf-8", errors="replace")
    if path.suffix == ".py":
        return python_units(source)
    if path.suffix == ".rs":
        return rust_units(source)
    return [source]


def sources(root: Path) -> list[Path]:
    found = []
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root)
        if any(part in _SKIPPED for part in relative.parts[:-1]):
            continue
        if path.is_file() and path.suffix in {".py", ".rs", ".md"}:
            found.append(path)
    return found


def digests(root: Path) -> tuple[list[int], int]:
    found: set[int] = set()
    files = sources(root)
    for path in files:
        try:
            pieces = units(path)
        except ShingleError as error:
            raise ShingleError(f"{path.relative_to(root)}: {error}") from error
        for unit in pieces:
            found.update(shingles(words(unit)))
    return sorted(found), len(files)


def normalized_name(name: str) -> str:
    return re.sub(r"[-_.]+", "-", name).lower()


def site_packages(venv: Path) -> Path:
    candidates = [venv / "Lib" / "site-packages", *sorted(venv.glob("lib/python*/site-packages"))]
    found = [candidate for candidate in candidates if candidate.is_dir()]
    if len(found) != 1:
        raise ShingleError(f"{venv} holds {len(found)} site-packages directories, not one")
    return found[0]


def locked_sources(lock: dict[str, Any]) -> dict[str, str]:
    kinds = {}
    for package in lock.get("package", []):
        source = package.get("source") or {}
        if len(source) != 1:
            raise ShingleError(f"uv.lock records {package.get('name')!r} with the source {source!r}")
        kinds[normalized_name(package["name"])] = next(iter(source))
    return kinds


def _metadata(info: Path) -> tuple[str, str]:
    name = version = None
    for line in (info / "METADATA").read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("Name: "):
            name = line[len("Name: ") :].strip()
        elif line.startswith("Version: "):
            version = line[len("Version: ") :].strip()
        elif not line:
            break
    if not name or not version:
        raise ShingleError(f"{info.name}/METADATA names no distribution and version")
    return name, version


def third_party(
    root: Path, reference: Iterable[int]
) -> tuple[dict[int, list[str]], list[str], int]:
    wanted = set(reference)
    kinds = locked_sources(tomllib.loads((root / "source" / "uv.lock").read_text(encoding="utf-8")))
    site = site_packages(root / ".venv")
    found: dict[int, set[str]] = {}
    read: list[str] = []
    files = 0
    for info in sorted(site.glob("*.dist-info")):
        name, version = _metadata(info)
        kind = kinds.get(normalized_name(name))
        if kind is None:
            raise ShingleError(
                f"{info.name} is installed but uv.lock does not name {name}, so nothing says "
                "who authored it; rebuild the environment with `repin.py materialize`"
            )
        if kind not in THIRD_PARTY_SOURCES:
            continue
        label = f"{name}=={version}"
        read.append(label)
        with (info / "RECORD").open(encoding="utf-8", newline="") as handle:
            listed = [row[0] for row in csv.reader(handle) if row]
        for relative in sorted(listed):
            path = site / relative
            if path.suffix not in THIRD_PARTY_SUFFIXES:
                continue
            if not path.is_file():
                raise ShingleError(f"{label} lists {relative} in its RECORD, which is missing")
            try:
                pieces = python_units(path.read_text(encoding="utf-8", errors="replace"))
            except ShingleError as error:
                raise ShingleError(f"{label} {relative}: {error}") from error
            files += 1
            for unit in pieces:
                for value in shingles(words(unit)):
                    if value in wanted:
                        found.setdefault(value, set()).add(label)
    return {value: sorted(labels) for value, labels in sorted(found.items())}, sorted(read), files


def layer_file(commit: str) -> Path:
    return LICENSING / f"third-party-{commit[:12]}.json"


def lockfile_digest(root: Path) -> str:
    return hashlib.sha256((root / "source" / "uv.lock").read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def layer(
    commit: str,
    attestation: dict[str, Any],
    subtracted: dict[int, list[str]],
    read: list[str],
    lockfile: str,
) -> dict[str, Any]:
    return {
        "schemaVersion": LAYER_SCHEMA,
        "commit": commit,
        "uvLockSha256": lockfile,
        "measuredOn": {"platform": attestation["platform"], "python": attestation["python"]},
        "distributions": read,
        "digests": {f"{value:016x}": labels for value, labels in subtracted.items()},
    }


def render_layer(content: dict[str, Any]) -> str:
    return json.dumps(content, indent=2) + "\n"


def write_layer(commit: str, content: dict[str, Any]) -> Path:
    target = layer_file(commit)
    target.parent.mkdir(parents=True, exist_ok=True)
    staged = target.with_suffix(".json.tmp")
    staged.write_text(render_layer(content), encoding="utf-8", newline="\n")
    staged.replace(target)
    return target


def digest_file(commit: str) -> Path:
    return LICENSING / f"shingles-{commit[:12]}.bin"


def encode(values: list[int]) -> bytes:
    return b"".join(struct.pack(">Q", value) for value in values)


def write(commit: str, values: list[int]) -> Path:
    payload = encode(values)
    if len(payload) > LIMIT:
        raise ShingleError(
            f"the digest set of {commit[:12]} would weigh {len(payload)} bytes, above the "
            f"{LIMIT}-byte limit; nothing was written. Decide the open question of "
            "tasks/prd-trustworthy-parity-v3.md (US-012) first: commit a Bloom filter over the "
            "digests instead of the sorted set, trading exactness for size"
        )
    target = digest_file(commit)
    target.parent.mkdir(parents=True, exist_ok=True)
    staged = target.with_suffix(".bin.tmp")
    staged.write_bytes(payload)
    staged.replace(target)
    return target
