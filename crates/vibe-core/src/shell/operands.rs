use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::command_policy::path_candidates;
use super::guardrails::host_word_split;
use super::lexer::{WordSplit, split_tokens};
use super::{ShellCommandLists, ShellFlavor, ShellPolicyContext, ShellResolver};
use crate::platform::{PathPolicyError, Platform, PolicyPath, parse_policy_path};
use crate::policy::path_grant_pattern_matches;
use crate::scratchpad::is_scratchpad_path;

const MUTATING_PATH_COMMANDS: [&str; 8] =
    ["cd", "chmod", "chown", "cp", "mkdir", "mv", "rm", "touch"];

pub(super) fn inspects_paths(program: &str) -> bool {
    MUTATING_PATH_COMMANDS.contains(&program)
        || crate::tools::config::shell_read_only_commands(true).contains(&program)
}

pub(super) fn collect_outside_paths(
    flavor: ShellFlavor,
    segments: &[String],
    context: &ShellPolicyContext,
) -> (Vec<String>, Vec<String>) {
    let mut paths = BTreeSet::new();
    let mut operands = Vec::new();
    if context.resolver == ShellResolver::Managed {
        if let Some(cwd) = &context.unpositioned_cwd {
            paths.insert(cwd.clone());
        } else if let Some(path) = escaping_directory(context, &context.working_directory) {
            paths.insert(path);
        }
    }
    let mode = match context.resolver {
        ShellResolver::Legacy => host_word_split(),
        ShellResolver::Managed => WordSplit::Posix,
    };
    for segment in segments {
        let tokens = split_tokens(segment, mode);
        let Some(program) = tokens.first() else {
            continue;
        };
        for token in path_candidates(&tokens, inspects_paths(program)) {
            if !looks_like_path(flavor, &token) {
                continue;
            }
            if let Some(path) = escaping_path(flavor, context, &token) {
                paths.insert(path);
            }
            operands.push(token);
        }
    }
    (paths.into_iter().collect(), operands)
}

pub(super) fn retain_ungranted(outside: &mut Vec<String>, lists: &ShellCommandLists) {
    outside.retain(|path| {
        !lists
            .allowlist
            .iter()
            .any(|pattern| path_grant_pattern_matches(path, pattern))
    });
}

pub(super) fn looks_like_path(flavor: ShellFlavor, token: &str) -> bool {
    token.starts_with('/')
        || token.starts_with('~')
        || token.starts_with('.')
        || token.contains('/')
        || token.contains('\\')
        || (flavor == ShellFlavor::GitBash && has_drive_prefix(token))
}

fn has_drive_prefix(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':')
}

pub(super) fn operand_platform(flavor: ShellFlavor) -> Platform {
    match flavor {
        ShellFlavor::Posix => Platform::Posix,
        ShellFlavor::GitBash => Platform::GitBash,
        ShellFlavor::Cmd | ShellFlavor::PowerShell => Platform::Windows,
    }
}

pub(super) fn escaping_path(
    flavor: ShellFlavor,
    context: &ShellPolicyContext,
    token: &str,
) -> Option<String> {
    let platform = operand_platform(flavor);
    let expanded = expand_home(token);
    let Ok(path) = normalize_operand(platform, context, &expanded) else {
        return Some(expanded);
    };
    let host = policy_path_to_host(&path);
    if let Some(host) = host.as_deref()
        && is_scratchpad_path(host, context.scratchpad.as_deref())
    {
        return None;
    }
    let lexically_inside = inside_any_root(&path, &context.roots);
    let inside = match host.as_deref() {
        Some(host) if host.exists() => {
            lexically_inside && host_path_is_authorized(&path, context) != Some(false)
        }
        Some(_) | None => lexically_inside,
    };
    (!inside).then(|| outside_name(&path))
}

pub(super) fn escaping_directory(
    context: &ShellPolicyContext,
    directory: &PolicyPath,
) -> Option<String> {
    let host = policy_path_to_host(directory);
    if let Some(host) = host.as_deref()
        && is_scratchpad_path(host, context.scratchpad.as_deref())
    {
        return None;
    }
    let inside = inside_any_root(directory, &context.roots)
        && match host.as_deref() {
            Some(host) if host.exists() => {
                host_path_is_authorized(directory, context) != Some(false)
            }
            Some(_) | None => true,
        };
    (!inside).then(|| outside_name(directory))
}

fn outside_name(path: &PolicyPath) -> String {
    match policy_path_to_host(path) {
        Some(host) => crate::platform::strip_verbatim_prefix(
            &crate::platform::resolve_lenient(&host).to_string_lossy(),
        ),
        None => render_policy_path(path),
    }
}

fn separator_for(platform: Platform) -> char {
    if platform == Platform::Windows {
        '\\'
    } else {
        '/'
    }
}

pub(super) fn render_policy_path(path: &PolicyPath) -> String {
    let separator = separator_for(path.platform);
    let mut rendered = path.root.clone();
    for component in &path.components {
        if !rendered.is_empty() && !rendered.ends_with(separator) {
            rendered.push(separator);
        }
        rendered.push_str(component);
    }
    if rendered.is_empty() {
        separator.to_string()
    } else {
        rendered
    }
}

pub(super) fn expand_home(token: &str) -> String {
    crate::platform::expand_home(Path::new(token))
        .to_string_lossy()
        .into_owned()
}

pub(super) fn normalize_operand(
    platform: Platform,
    context: &ShellPolicyContext,
    operand: &str,
) -> Result<PolicyPath, PathPolicyError> {
    match parse_policy_path(platform, operand) {
        Ok(parsed) => Ok(position(context, parsed)),
        Err(PathPolicyError::ParentTraversal) => fold_traversal(platform, context, operand),
        Err(error) => Err(error),
    }
}

fn position(context: &ShellPolicyContext, mut parsed: PolicyPath) -> PolicyPath {
    if parsed.root.is_empty() {
        let mut combined = context.working_directory.clone();
        combined.components.extend(parsed.components);
        return combined;
    }
    parsed.platform = context.platform;
    parsed
}

fn fold_traversal(
    platform: Platform,
    context: &ShellPolicyContext,
    operand: &str,
) -> Result<PolicyPath, PathPolicyError> {
    let separators = path_separators(platform);
    let mut offset = 0_usize;
    let mut head_end = operand.len();
    for part in operand.split(separators) {
        if part == ".." {
            head_end = offset;
            break;
        }
        offset += part.len() + 1;
    }
    let (head, rest) = operand.split_at(head_end);
    let mut folded = if head.is_empty() {
        context.working_directory.clone()
    } else {
        position(context, parse_policy_path(platform, head)?)
    };
    for part in rest.split(separators) {
        match part {
            "" | "." => {}
            ".." => {
                if folded.components.pop().is_none() && folded.root.is_empty() {
                    return Err(PathPolicyError::ParentTraversal);
                }
            }
            component => folded.components.push(component.to_owned()),
        }
    }
    Ok(folded)
}

fn path_separators(platform: Platform) -> &'static [char] {
    if platform == Platform::Posix {
        &['/']
    } else {
        &['/', '\\']
    }
}

fn inside_any_root(path: &PolicyPath, roots: &[PolicyPath]) -> bool {
    roots.iter().any(|root| {
        root.root.eq_ignore_ascii_case(&path.root)
            && path.components.len() >= root.components.len()
            && path
                .components
                .iter()
                .zip(&root.components)
                .all(|(left, right)| {
                    if path.platform == Platform::Windows {
                        left.eq_ignore_ascii_case(right)
                    } else {
                        left == right
                    }
                })
    })
}

fn host_path_is_authorized(path: &PolicyPath, context: &ShellPolicyContext) -> Option<bool> {
    let working_directory = policy_path_to_host(&context.working_directory)?;
    crate::platform::canonicalize(&working_directory).ok()?;
    let candidate = policy_path_to_host(path)?;
    let canonical = match crate::platform::canonicalize(candidate) {
        Ok(canonical) => canonical,
        Err(_) => return Some(false),
    };
    Some(context.roots.iter().any(|root| {
        policy_path_to_host(root)
            .and_then(|root| crate::platform::canonicalize(root).ok())
            .is_some_and(|root| canonical.starts_with(root))
    }))
}

pub(super) fn policy_path_to_host(path: &PolicyPath) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        if path.platform != Platform::Posix {
            return None;
        }
        let mut result = PathBuf::from(&path.root);
        result.extend(&path.components);
        Some(result)
    }
    #[cfg(windows)]
    {
        if path.platform == Platform::Posix {
            return None;
        }
        let mut result = PathBuf::from(&path.root);
        result.extend(&path.components);
        Some(result)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}
