#!/usr/bin/env python3

from __future__ import annotations

import os
from pathlib import Path

EXPECTED_COMMIT = "c96a6dbb34d34f8a868b3f67b279ecabbf1aa616"

PREVIOUS_COMMIT = ""

EXPECTED_VERSION = "3.1.0"


DEFAULT_REFERENCE = Path(
    os.environ.get("VIBE_REFERENCE") or "/home/arthur/dev/mistral-vibe"
)
