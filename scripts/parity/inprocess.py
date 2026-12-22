from __future__ import annotations

from collections.abc import Callable, Iterator
import contextlib
import hashlib
import os
import socket
from typing import Any

from reference import OracleError


class SocketGuard:
    def __init__(self) -> None:
        self.attempts: list[str] = []
        self._installed = False

    def refuse(self, name: str) -> Callable[..., Any]:
        def raiser(*arguments: Any, **keywords: Any) -> Any:
            self.attempts.append(name)
            raise OracleError(f"the capture attempted network access through {name}")

        return raiser

    def install(self) -> None:
        if self._installed:
            return
        self._installed = True
        socket.socket.connect = self.refuse("socket.connect")  # type: ignore[method-assign]
        socket.socket.connect_ex = self.refuse("socket.connect_ex")  # type: ignore[method-assign]
        socket.create_connection = self.refuse("socket.create_connection")  # type: ignore[assignment]
        socket.getaddrinfo = self.refuse("socket.getaddrinfo")  # type: ignore[assignment]


@contextlib.contextmanager
def patched_environ(values: dict[str, str | None]) -> Iterator[None]:
    originals = {name: os.environ.get(name) for name in values}
    for name, value in values.items():
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value
    try:
        yield
    finally:
        for name, original in originals.items():
            if original is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = original


@contextlib.contextmanager
def patched(target: Any, name: str, value: Any) -> Iterator[None]:
    original = getattr(target, name)
    setattr(target, name, value)
    try:
        yield
    finally:
        setattr(target, name, original)


def digest(value: str) -> dict[str, Any]:
    return {
        "prose": len(value),
        "sha256": hashlib.sha256(value.encode("utf-8")).hexdigest(),
    }
