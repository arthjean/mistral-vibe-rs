from __future__ import annotations

from collections.abc import Iterator
import contextlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
from typing import Any, Protocol

WINDOWS_BASE = ("SystemRoot", "SystemDrive", "windir", "COMSPEC", "PATHEXT", "TEMP", "TMP")

WINDOWS_USER_DIRECTORIES = ("APPDATA", "LOCALAPPDATA")


def windows_base(home: str | None = None) -> dict[str, str]:
    if os.name != "nt":
        return {}
    base = {
        name: os.environ[name]
        for name in WINDOWS_BASE + WINDOWS_USER_DIRECTORIES
        if name in os.environ
    }
    if home is not None:
        base["USERPROFILE"] = home
    return base


NO_KEYRING_BACKEND = "keyring.backends.fail.Keyring"


def keyring_isolation(platform: str | None = None) -> dict[str, str]:
    if (os.name if platform is None else platform) != "nt":
        return {}
    return {"PYTHON_KEYRING_BACKEND": NO_KEYRING_BACKEND}


def isolated(
    home: str | os.PathLike[str], vibe_home: str | os.PathLike[str], **variables: str
) -> dict[str, str]:
    home = str(home)
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": home,
        **windows_base(home),
        "VIBE_HOME": str(vibe_home),
        **variables,
        "LANG": "C.UTF-8",
        "TERM": "dumb",
        "NO_COLOR": "1",
        "CI": "true",
        "DBUS_SESSION_BUS_ADDRESS": "unix:path=/nonexistent",
        **keyring_isolation(),
        "PYTHONHASHSEED": "0",
    }


def remove_tree(path: str | os.PathLike[str], missing_ok: bool = False) -> None:
    if missing_ok and not os.path.lexists(path):
        return

    def retry(function, target, _error) -> None:
        os.chmod(os.path.dirname(target), stat.S_IRWXU)
        if not os.path.islink(target):
            os.chmod(target, stat.S_IRWXU)
        function(target)

    if sys.version_info >= (3, 12):
        shutil.rmtree(Path(path), onexc=retry)
    else:
        shutil.rmtree(Path(path), onerror=retry)


@contextlib.contextmanager
def scratch_root(prefix: str) -> Iterator[Path]:
    root = Path(tempfile.mkdtemp(prefix=prefix)).resolve()
    try:
        yield root
    finally:
        remove_tree(root)


def git_isolated(global_config: str | None = os.devnull, **variables: str) -> dict[str, str]:
    isolated = {"GIT_CONFIG_NOSYSTEM": "1"}
    if global_config is not None:
        isolated["GIT_CONFIG_GLOBAL"] = global_config
    return {**isolated, **variables}


def path_spellings(path: str) -> list[str]:
    if os.name != "nt" or "\\" not in path:
        return [path]
    folded = path.lower()
    spellings = [path, json.dumps(path)[1:-1], path.replace("\\", "/")]
    if folded != path:
        spellings += [folded, json.dumps(folded)[1:-1]]
    return spellings


_ROOTED_PATH = re.compile(r"\$(?:WS|ROOT|HOME|VIBE_HOME|VH)/[^\s\"'`<>]*")


def native_path(template: str, value: str) -> str:
    if os.name != "nt" or not _ROOTED_PATH.fullmatch(template):
        return value
    return value.replace("/", "\\")


def posix_tails(value: str, placeholders: list[str]) -> str:
    if os.name != "nt" or "\\" not in value:
        return value
    pattern = re.compile(
        "("
        + "|".join(re.escape(placeholder) for placeholder in placeholders)
        + r")((?:\\\\|\\)[^\s\"'`<>]*)"
    )
    return pattern.sub(
        lambda match: match.group(1) + match.group(2).replace("\\\\", "/").replace("\\", "/"),
        value,
    )


_CTRL_C = """
import ctypes, sys
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
kernel32.FreeConsole()
if not kernel32.AttachConsole(int(sys.argv[1])):
    sys.exit("AttachConsole failed: %d" % ctypes.get_last_error())
kernel32.SetConsoleCtrlHandler(None, True)
if not kernel32.GenerateConsoleCtrlEvent(0, 0):
    sys.exit("GenerateConsoleCtrlEvent failed: %d" % ctypes.get_last_error())
"""


def interruptible() -> dict[str, Any]:
    if sys.platform != "win32":
        return {}
    import ctypes

    ctypes.WinDLL("kernel32").SetConsoleCtrlHandler(None, False)
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = 0
    return {"creationflags": subprocess.CREATE_NEW_CONSOLE, "startupinfo": startup}


def interrupt(process: subprocess.Popen) -> None:
    if sys.platform != "win32":
        process.send_signal(signal.SIGINT)
        return
    subprocess.run(
        [sys.executable, "-c", _CTRL_C, str(process.pid)],
        check=True,
        timeout=30,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )


class CredentialVault(Protocol):
    def holder(self, target: str) -> str | None:
        pass

    def delete(self, target: str) -> None:
        pass


class WindowsVault:
    def __init__(self) -> None:
        import ctypes
        from ctypes import wintypes

        class Credential(ctypes.Structure):
            _fields_ = [
                ("Flags", wintypes.DWORD),
                ("Type", wintypes.DWORD),
                ("TargetName", wintypes.LPWSTR),
                ("Comment", wintypes.LPWSTR),
                ("LastWritten", wintypes.FILETIME),
                ("CredentialBlobSize", wintypes.DWORD),
                ("CredentialBlob", ctypes.c_void_p),
                ("Persist", wintypes.DWORD),
                ("AttributeCount", wintypes.DWORD),
                ("Attributes", ctypes.c_void_p),
                ("TargetAlias", wintypes.LPWSTR),
                ("UserName", wintypes.LPWSTR),
            ]

        self._ctypes = ctypes
        self._credential = Credential
        self._advapi32 = getattr(ctypes, "WinDLL")("advapi32", use_last_error=True)  # noqa: B009

    GENERIC = 1

    def holder(self, target: str) -> str | None:
        found = self._ctypes.POINTER(self._credential)()
        if not self._advapi32.CredReadW(target, self.GENERIC, 0, self._ctypes.byref(found)):
            return None
        try:
            return found.contents.UserName
        finally:
            self._advapi32.CredFree(found)

    def delete(self, target: str) -> None:
        self._advapi32.CredDeleteW(target, self.GENERIC, 0)


def forget_credential(service: str, account: str, vault: CredentialVault | None = None) -> None:
    if vault is None:
        if os.name != "nt":
            return
        vault = WindowsVault()
    if vault.holder(service) == account:
        vault.delete(service)
    for target in (f"{account}@{service}", f"{account}.{service}"):
        vault.delete(target)
