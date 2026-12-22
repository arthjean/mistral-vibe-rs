const SHELL_ALLOWLIST_COMMON: [&str; 7] = [
    "cd",
    "echo",
    "git diff",
    "git log",
    "git status",
    "tree",
    "whoami",
];

pub const SHELL_READ_ONLY_POSIX: [&str; 37] = [
    "basename",
    "cat",
    "comm",
    "cut",
    "date",
    "diff",
    "dirname",
    "du",
    "file",
    "find",
    "fmt",
    "fold",
    "grep",
    "head",
    "join",
    "less",
    "ls",
    "md5sum",
    "more",
    "nl",
    "od",
    "paste",
    "pwd",
    "readlink",
    "sha1sum",
    "sha256sum",
    "shasum",
    "sort",
    "stat",
    "sum",
    "tac",
    "tail",
    "tr",
    "uname",
    "uniq",
    "wc",
    "which",
];

pub const SHELL_READ_ONLY_WINDOWS: [&str; 6] = ["dir", "findstr", "more", "type", "ver", "where"];

const SHELL_DENYLIST_POSIX: [&str; 14] = [
    "gdb", "pdb", "passwd", "nano", "vim", "vi", "emacs", "bash -i", "sh -i", "zsh -i", "fish -i",
    "dash -i", "screen", "tmux",
];

const SHELL_DENYLIST_WINDOWS: [&str; 7] = [
    "gdb",
    "pdb",
    "passwd",
    "cmd /k",
    "powershell -NoExit",
    "pwsh -NoExit",
    "notepad",
];

const SHELL_DENYLIST_STANDALONE_POSIX: [&str; 11] = [
    "python", "python3", "ipython", "bash", "sh", "nohup", "vi", "vim", "emacs", "nano", "su",
];

const SHELL_DENYLIST_STANDALONE_WINDOWS: [&str; 7] = [
    "python",
    "python3",
    "ipython",
    "cmd",
    "powershell",
    "pwsh",
    "notepad",
];

#[must_use]
pub fn shell_read_only_commands(posix_shell: bool) -> &'static [&'static str] {
    if posix_shell {
        &SHELL_READ_ONLY_POSIX
    } else {
        &SHELL_READ_ONLY_WINDOWS
    }
}

#[must_use]
pub fn shell_allowlist(posix_shell: bool) -> Vec<&'static str> {
    SHELL_ALLOWLIST_COMMON
        .iter()
        .copied()
        .chain(shell_read_only_commands(posix_shell).iter().copied())
        .collect()
}

#[must_use]
pub fn shell_denylist(posix_shell: bool) -> &'static [&'static str] {
    if posix_shell {
        &SHELL_DENYLIST_POSIX
    } else {
        &SHELL_DENYLIST_WINDOWS
    }
}

#[must_use]
pub fn shell_denylist_standalone(posix_shell: bool) -> &'static [&'static str] {
    if posix_shell {
        &SHELL_DENYLIST_STANDALONE_POSIX
    } else {
        &SHELL_DENYLIST_STANDALONE_WINDOWS
    }
}
