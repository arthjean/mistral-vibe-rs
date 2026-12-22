from __future__ import annotations

from typing import Any


def cases() -> list[dict[str, Any]]:
    return [
        {
            "tool": "todo",
            "case": "write-two",
            "args": {
                "action": "write",
                "todos": [
                    {"id": "one", "content": "first task", "status": "pending"},
                    {"id": "two", "content": "second task", "status": "in_progress"},
                ],
            },
        },
        {"tool": "todo", "case": "read-empty", "args": {"action": "read"}},
        {
            "tool": "todo",
            "case": "duplicate-identifiers",
            "args": {
                "action": "write",
                "todos": [
                    {"id": "same", "content": "first", "status": "pending"},
                    {"id": "same", "content": "second", "status": "pending"},
                ],
            },
        },
        {
            "tool": "todo",
            "case": "write-empty-list",
            "args": {"action": "write", "todos": []},
        },
    ]
