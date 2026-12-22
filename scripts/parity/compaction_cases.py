from __future__ import annotations

from typing import Any


def summary_cases() -> list[dict[str, Any]]:
    return [
        {"case": "plain", "text": "<summary>done</summary>"},
        {"case": "surrounded", "text": "before <summary>done</summary> after"},
        {"case": "multiline", "text": "<summary>\nline one\nline two\n</summary>"},
        {"case": "whitespace-only", "text": "<summary>   \n  </summary>"},
        {"case": "empty-element", "text": "<summary></summary>"},
        {"case": "absent", "text": "no element at all"},
        {"case": "unclosed", "text": "<summary>never closed"},
        {"case": "two-elements", "text": "<summary>first</summary><summary>second</summary>"},
        {"case": "unclosed-then-closed", "text": "<summary>first<summary>second</summary>"},
        {"case": "close-before-open", "text": "</summary>stray<summary>real</summary>"},
        {"case": "uppercase-tag", "text": "<SUMMARY>loud</SUMMARY>"},
        {"case": "attribute-on-tag", "text": "<summary lang='en'>tagged</summary>"},
        {"case": "crlf-and-tabs", "text": "<summary>\r\n\tkept\t\r\n</summary>"},
        {"case": "unicode-spaces", "text": "<summary> 　kept </summary>"},
        {"case": "separators-around-text", "text": "<summary>\x1ckept\x1f</summary>"},
        {"case": "separators-only", "text": "<summary>\x1c\x1d\x1e\x1f</summary>"},
    ]
