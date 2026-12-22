use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::platform::Platform;
use crate::shell::{ShellConfig, ShellFlavor};
use crate::tools::ToolError;
use crate::tools::config::ToolConfigResolver;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellRollout {
    #[default]
    Legacy,
    Managed,
}

impl ShellRollout {
    #[must_use]
    pub fn from_config(config: &ToolConfigResolver) -> Self {
        if config.managed_shell_tools_enabled() {
            Self::Managed
        } else {
            Self::Legacy
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellFamily {
    Bash,
    GitBash,
    PowerShell,
}

impl ShellFamily {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::GitBash => "git_bash",
            Self::PowerShell => "powershell",
        }
    }

    pub(super) fn uses_posix_shell(self) -> bool {
        matches!(self, Self::Bash | Self::GitBash)
    }

    pub(super) fn unset_environment(self, managed: bool) -> Vec<String> {
        if self == Self::Bash && !managed && !cfg!(windows) {
            vec!["LC_ALL".to_owned()]
        } else {
            Vec::new()
        }
    }

    pub(super) fn tool_name(self, suffix: &str) -> String {
        format!("{}_{suffix}", self.name())
    }

    pub(super) fn environment(self, managed: bool) -> Vec<(String, String)> {
        let inherited = |key: &str, fallback: &str| {
            (
                key.to_owned(),
                std::env::var(key)
                    .ok()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| fallback.to_owned()),
            )
        };
        let owned = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect::<Vec<_>>()
        };
        match (self, managed) {
            (Self::Bash, false) if cfg!(windows) => owned(&[
                ("CI", "true"),
                ("NONINTERACTIVE", "1"),
                ("NO_TTY", "1"),
                ("GIT_PAGER", "more"),
                ("PAGER", "more"),
            ]),
            (Self::Bash, false) => owned(&[
                ("CI", "true"),
                ("NONINTERACTIVE", "1"),
                ("NO_TTY", "1"),
                ("TERM", "dumb"),
                ("DEBIAN_FRONTEND", "noninteractive"),
                ("GIT_PAGER", "cat"),
                ("PAGER", "cat"),
                ("LESS", "-FX"),
                ("LC_CTYPE", "C.UTF-8"),
            ]),
            (Self::Bash | Self::GitBash, true) => {
                let mut environment = vec![
                    inherited("TERM", "xterm-256color"),
                    inherited("COLUMNS", "120"),
                    inherited("LINES", "40"),
                ];
                environment.extend(owned(&[
                    ("GIT_PAGER", "cat"),
                    ("PAGER", "cat"),
                    ("LESS", "-FX"),
                    ("DEBIAN_FRONTEND", "noninteractive"),
                ]));
                environment
            }
            (Self::GitBash, false) => owned(&[
                ("CI", "true"),
                ("NONINTERACTIVE", "1"),
                ("NO_TTY", "1"),
                ("TERM", "dumb"),
                ("GIT_PAGER", "cat"),
                ("PAGER", "cat"),
                ("LESS", "-FX"),
            ]),
            (Self::PowerShell, false) => owned(&[
                ("CI", "true"),
                ("NONINTERACTIVE", "1"),
                ("NO_TTY", "1"),
                ("GIT_PAGER", "more"),
                ("PAGER", "more"),
            ]),
            (Self::PowerShell, true) => owned(&[("GIT_PAGER", "more"), ("PAGER", "more")]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShells {
    pub platform: Platform,
    pub git_bash: Option<PathBuf>,
    pub powershell: Option<PathBuf>,
}

impl HostShells {
    #[must_use]
    pub fn detect() -> Self {
        if !cfg!(windows) {
            return Self {
                platform: Platform::Posix,
                git_bash: None,
                powershell: None,
            };
        }
        let directories = std::env::var_os("PATH")
            .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
            .unwrap_or_default();
        Self {
            platform: Platform::Windows,
            git_bash: find_git_bash(&directories),
            powershell: find_powershell(&directories),
        }
    }

    #[must_use]
    pub fn command_environment(&self) -> CommandEnvironment {
        match self.platform {
            Platform::Windows if self.git_bash.is_some() => CommandEnvironment::GitBash,
            Platform::Windows => CommandEnvironment::PowerShell,
            Platform::Posix | Platform::GitBash => CommandEnvironment::Unix,
        }
    }

    pub fn command_shell(
        &self,
        configured: Option<&str>,
        environment: &BTreeMap<String, String>,
    ) -> Result<ShellConfig, String> {
        let configured = configured.filter(|value| !value.is_empty());
        let family = self.command_environment();
        let executable = match (family, configured) {
            (CommandEnvironment::Unix, _) => {
                return posix_command_shell(configured, environment).map(|executable| {
                    ShellConfig {
                        flavor: ShellFlavor::Posix,
                        executable,
                        arguments: vec!["-lc".to_owned()],
                    }
                });
            }
            (_, Some(configured)) => {
                let resolved = resolve_windows_executable(configured)
                    .ok_or_else(|| format!("configured shell is not executable: {configured}"))?;
                let expected = match family {
                    CommandEnvironment::GitBash => WindowsShellKind::Bash,
                    _ => WindowsShellKind::PowerShell,
                };
                if windows_shell_family(&resolved) != expected {
                    return Err(format!(
                        "configured shell is not a {} shell: {configured}",
                        family.name()
                    ));
                }
                resolved
            }
            (CommandEnvironment::GitBash, None) => self
                .git_bash
                .clone()
                .ok_or_else(|| "no Git Bash shell found".to_owned())?,
            (CommandEnvironment::PowerShell, None) => self.powershell.clone().ok_or_else(|| {
                "no PowerShell shell found; tried pwsh.exe, powershell.exe".to_owned()
            })?,
        };
        Ok(ShellConfig {
            flavor: match family {
                CommandEnvironment::GitBash => ShellFlavor::GitBash,
                _ => ShellFlavor::PowerShell,
            },
            arguments: windows_shell_arguments(&executable),
            executable,
        })
    }

    #[must_use]
    pub fn legacy_shell(&self) -> ShellConfig {
        legacy_bash_config(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandEnvironment {
    Unix,
    GitBash,
    PowerShell,
}

impl CommandEnvironment {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Unix => "unix",
            Self::GitBash => "git_bash",
            Self::PowerShell => "powershell",
        }
    }

    #[must_use]
    pub fn config_tool(self) -> &'static str {
        match self {
            Self::Unix => "bash",
            other => other.name(),
        }
    }
}

fn posix_command_shell(
    configured: Option<&str>,
    environment: &BTreeMap<String, String>,
) -> Result<PathBuf, String> {
    let search = environment
        .get("PATH")
        .map(String::as_str)
        .unwrap_or_default();
    let which = |name: &str| {
        if name.contains(std::path::MAIN_SEPARATOR) {
            return is_executable_file(Path::new(name)).then(|| PathBuf::from(name));
        }
        std::env::split_paths(search)
            .map(|directory| directory.join(name))
            .find(|candidate| is_executable_file(candidate))
    };
    if let Some(configured) = configured {
        return which(configured).ok_or_else(|| "configured shell is not executable".to_owned());
    }
    ["zsh", "bash", "sh"]
        .into_iter()
        .find_map(which)
        .or_else(|| {
            [
                "/bin/zsh",
                "/usr/bin/zsh",
                "/bin/bash",
                "/usr/bin/bash",
                "/bin/sh",
                "/usr/bin/sh",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|candidate| is_executable_file(candidate))
        })
        .ok_or_else(|| "no POSIX shell found".to_owned())
}

pub(super) fn find_git_bash(directories: &[PathBuf]) -> Option<PathBuf> {
    let install_roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    find_git_bash_under(directories, &install_roots)
}

pub(super) fn find_git_bash_under(
    directories: &[PathBuf],
    install_roots: &[PathBuf],
) -> Option<PathBuf> {
    let scanned = directories
        .iter()
        .map(|directory| directory.join("bash.exe"))
        .find(|candidate| candidate.is_file() && !is_wsl_launcher(candidate));
    if scanned.is_some() {
        return scanned;
    }
    if let Some(root) = directories
        .iter()
        .map(|directory| directory.join("git.exe"))
        .find(|candidate| candidate.is_file())
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        let sibling = ["bin/bash.exe", "usr/bin/bash.exe"]
            .into_iter()
            .map(|relative| root.join(relative))
            .find(|candidate| candidate.is_file());
        if sibling.is_some() {
            return sibling;
        }
    }
    install_roots
        .iter()
        .flat_map(|base| {
            ["Git/bin/bash.exe", "Programs/Git/bin/bash.exe"].map(|relative| base.join(relative))
        })
        .find(|candidate| candidate.is_file())
}

pub(super) fn is_wsl_launcher(candidate: &Path) -> bool {
    let normalized = candidate
        .to_string_lossy()
        .replace('\\', "/")
        .to_lowercase();
    normalized.ends_with("/system32/bash.exe")
        || normalized.ends_with("/system32/bash")
        || normalized.ends_with("/microsoft/windowsapps/bash.exe")
        || normalized.ends_with("/microsoft/windowsapps/bash")
}

pub(super) fn find_powershell(directories: &[PathBuf]) -> Option<PathBuf> {
    ["pwsh.exe", "powershell.exe"].into_iter().find_map(|name| {
        directories
            .iter()
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
    })
}

pub(super) fn published_family(
    host: &HostShells,
    rollout: ShellRollout,
) -> Option<(ShellFamily, bool)> {
    let managed = rollout == ShellRollout::Managed;
    if host.platform != Platform::Windows {
        return Some((ShellFamily::Bash, managed));
    }
    if !managed {
        return Some((ShellFamily::Bash, false));
    }
    if host.git_bash.is_some() {
        return Some((ShellFamily::GitBash, true));
    }
    host.powershell
        .is_some()
        .then_some((ShellFamily::PowerShell, true))
}

pub(super) fn family_config(family: ShellFamily, host: &HostShells) -> Option<ShellConfig> {
    match family {
        ShellFamily::Bash => Some(legacy_bash_config(host)),
        ShellFamily::GitBash => host.git_bash.clone().map(|executable| ShellConfig {
            flavor: ShellFlavor::GitBash,
            arguments: windows_shell_arguments(&executable),
            executable,
        }),
        ShellFamily::PowerShell => host.powershell.clone().map(|executable| ShellConfig {
            flavor: ShellFlavor::PowerShell,
            arguments: windows_shell_arguments(&executable),
            executable,
        }),
    }
}

const POSIX_SHELL_LADDER: [&str; 9] = [
    "zsh",
    "/bin/zsh",
    "/usr/bin/zsh",
    "bash",
    "/bin/bash",
    "/usr/bin/bash",
    "sh",
    "/bin/sh",
    "/usr/bin/sh",
];

pub(super) fn resolve_session_shell(
    family: ShellFamily,
    default: &ShellConfig,
    requested: Option<&str>,
    configured: Option<&str>,
) -> Result<ShellConfig, ToolError> {
    let requested = requested.filter(|value| !value.is_empty());
    let configured = configured.filter(|value| !value.is_empty());
    match family {
        ShellFamily::Bash => {
            let executable = if let Some(requested) = requested {
                resolve_posix_executable(requested).ok_or_else(|| {
                    ToolError::Execution(format!("requested shell is not executable: {requested}"))
                })?
            } else if let Some(configured) = configured {
                resolve_posix_executable(configured).ok_or_else(|| {
                    ToolError::Execution(format!(
                        "configured shell is not executable: {configured}"
                    ))
                })?
            } else {
                POSIX_SHELL_LADDER
                    .iter()
                    .find_map(|candidate| resolve_posix_executable(candidate))
                    .ok_or_else(|| {
                        ToolError::Execution(
                            "no POSIX shell found; expected zsh, bash, or sh".to_owned(),
                        )
                    })?
            };
            Ok(ShellConfig {
                flavor: default.flavor,
                executable,
                arguments: vec!["-lc".to_owned()],
            })
        }
        ShellFamily::GitBash | ShellFamily::PowerShell => {
            let Some(source) = requested.or(configured) else {
                return Ok(default.clone());
            };
            let Some(executable) = resolve_windows_executable(source) else {
                let kind = if requested.is_some() {
                    "requested"
                } else {
                    "configured"
                };
                return Err(ToolError::Execution(format!(
                    "{kind} shell is not executable: {source}"
                )));
            };
            let resolved_family = windows_shell_family(&executable);
            match (family, resolved_family) {
                (ShellFamily::GitBash, WindowsShellKind::Bash)
                | (ShellFamily::PowerShell, WindowsShellKind::PowerShell) => {}
                (ShellFamily::GitBash, _) => {
                    return Err(ToolError::Execution(format!(
                        "the Git Bash shell override points at {source}, which is not bash.exe"
                    )));
                }
                _ => {
                    return Err(ToolError::Execution(format!(
                        "the PowerShell shell override points at {source}, which is neither \
                         pwsh.exe nor powershell.exe"
                    )));
                }
            }
            Ok(ShellConfig {
                flavor: default.flavor,
                arguments: windows_shell_arguments(&executable),
                executable,
            })
        }
    }
}

pub(super) fn resolve_posix_executable(candidate: &str) -> Option<PathBuf> {
    let expanded = crate::platform::expand_home(Path::new(candidate));
    if candidate.contains('/') {
        return is_executable_file(&expanded).then_some(expanded);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(candidate))
        .find(|found| is_executable_file(found))
}

fn resolve_windows_executable(candidate: &str) -> Option<PathBuf> {
    let expanded = crate::platform::expand_home(Path::new(candidate));
    if candidate.contains(['/', '\\', ':']) {
        return expanded.is_file().then_some(expanded);
    }
    let path = std::env::var_os("PATH")?;
    let extensions = std::env::var("PATHEXT")
        .ok()
        .filter(|_| cfg!(windows))
        .map(|value| {
            value
                .split(';')
                .filter(|suffix| !suffix.is_empty())
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    std::env::split_paths(&path).find_map(|directory| {
        let exact = directory.join(candidate);
        if exact.is_file() {
            return Some(exact);
        }
        extensions
            .iter()
            .map(|suffix| directory.join(format!("{candidate}{suffix}")))
            .find(|found| found.is_file())
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowsShellKind {
    PowerShell,
    Bash,
    Custom,
}

pub(super) fn windows_shell_family(executable: &Path) -> WindowsShellKind {
    let name = executable
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    match name.as_str() {
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => WindowsShellKind::PowerShell,
        "bash" | "bash.exe" => WindowsShellKind::Bash,
        _ => WindowsShellKind::Custom,
    }
}

pub(super) fn legacy_bash_config(host: &HostShells) -> ShellConfig {
    match host.platform {
        Platform::Posix | Platform::GitBash => ShellConfig {
            flavor: ShellFlavor::Posix,
            executable: legacy_posix_shell(),
            arguments: vec!["-c".to_owned()],
        },
        Platform::Windows => match &host.git_bash {
            Some(bash) => ShellConfig {
                flavor: ShellFlavor::GitBash,
                executable: bash.clone(),
                arguments: vec!["-c".to_owned()],
            },
            None => ShellConfig {
                flavor: ShellFlavor::Cmd,
                executable: windows_cmd_path(),
                arguments: vec!["/d".to_owned(), "/c".to_owned()],
            },
        },
    }
}

pub(super) fn legacy_posix_shell() -> PathBuf {
    std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .map_or_else(|| PathBuf::from("/bin/sh"), PathBuf::from)
}

#[must_use]
pub fn is_cmd(program: &Path) -> bool {
    let name = program
        .to_string_lossy()
        .trim_matches('"')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    name == "cmd" || name == "cmd.exe"
}

pub(super) fn windows_cmd_path() -> PathBuf {
    if let Some(comspec) = std::env::var("COMSPEC")
        .ok()
        .filter(|comspec| is_cmd(Path::new(comspec)))
    {
        return PathBuf::from(comspec);
    }
    if let Ok(root) = std::env::var("SystemRoot") {
        return PathBuf::from(format!("{}\\System32\\cmd.exe", root.trim_matches('"')));
    }
    PathBuf::from("cmd.exe")
}

pub(super) fn windows_shell_arguments(executable: &Path) -> Vec<String> {
    let name = executable
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    match name.as_str() {
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => {
            vec![
                "-NoLogo".to_owned(),
                "-NoProfile".to_owned(),
                "-Command".to_owned(),
            ]
        }
        "bash" | "bash.exe" => vec!["-c".to_owned()],
        _ => Vec::new(),
    }
}
