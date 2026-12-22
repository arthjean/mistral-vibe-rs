use std::path::Path;
use std::time::{Duration, Instant};

use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

use super::{Workspace, WorkspaceError, path_display};
use crate::tools::config::{GrepConfig, ToolConfigResolver};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    pub limit: usize,
    pub use_default_ignore: bool,
    pub exclude_patterns: Vec<String>,
    pub codeignore_file: String,
    pub timeout: Option<Duration>,
    pub max_output_bytes: usize,
    pub sensitive_patterns: Vec<String>,
}

impl SearchOptions {
    #[must_use]
    pub fn from_config(
        config: &GrepConfig,
        requested_limit: Option<usize>,
        use_default_ignore: bool,
    ) -> Self {
        Self {
            limit: requested_limit
                .filter(|limit| *limit > 0)
                .unwrap_or(config.default_max_matches),
            use_default_ignore,
            exclude_patterns: config.exclude_patterns.clone(),
            codeignore_file: config.codeignore_file.clone(),
            timeout: (config.default_timeout > 0)
                .then(|| Duration::from_secs(config.default_timeout)),
            max_output_bytes: config.max_output_bytes,
            sensitive_patterns: config.shared.sensitive_patterns.clone(),
        }
    }
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self::from_config(&ToolConfigResolver::new().view("grep"), None, true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepOutcome {
    pub matches: String,
    pub match_count: usize,
    pub was_truncated: bool,
}

struct Hit {
    path: String,
    line: u64,
    text: String,
}

pub(super) fn run(
    workspace: &Workspace,
    requested: &str,
    pattern: &str,
    options: &SearchOptions,
) -> Result<GrepOutcome, WorkspaceError> {
    if pattern.trim().is_empty() {
        return Err(WorkspaceError::EmptyPattern);
    }
    let relative = workspace
        .located(Path::new(requested), true)
        .map_err(|error| match error {
            WorkspaceError::Io { .. } => WorkspaceError::MissingSearchPath(requested.to_owned()),
            other => other,
        })?;
    let absolute = workspace.root().join(&relative);
    let is_directory = absolute.is_dir();

    let matcher = RegexMatcherBuilder::new()
        .case_smart(true)
        .line_terminator(Some(b'\n'))
        .build(pattern)
        .map_err(|error| WorkspaceError::InvalidPattern(error.to_string()))?;

    let deadline = options.timeout.map(|timeout| Instant::now() + timeout);
    let per_file_cap = options.limit.saturating_add(1);

    let mut hits = Vec::new();
    if is_directory {
        let excludes = exclusions(workspace, options);
        let mut overrides = OverrideBuilder::new(&absolute);
        for pattern in &excludes {
            overrides
                .add(&format!("!{pattern}"))
                .map_err(|error| WorkspaceError::InvalidPattern(error.to_string()))?;
        }
        let overrides = overrides
            .build()
            .map_err(|error| WorkspaceError::InvalidPattern(error.to_string()))?;
        let honor_ignore = options.use_default_ignore;
        let walk = WalkBuilder::new(&absolute)
            .overrides(overrides)
            .standard_filters(false)
            .hidden(true)
            .parents(honor_ignore)
            .ignore(honor_ignore)
            .git_ignore(honor_ignore)
            .git_global(honor_ignore)
            .git_exclude(honor_ignore)
            .build();
        for entry in walk {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(WorkspaceError::SearchTimeout {
                    seconds: options.timeout.unwrap_or_default().as_secs(),
                });
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            if is_sensitive(entry.path(), options) {
                continue;
            }
            let display = match entry.path().strip_prefix(&absolute) {
                Ok(inside) => joined_display(requested, inside),
                Err(_) => path_display(entry.path()),
            };
            collect(&matcher, entry.path(), &display, per_file_cap, &mut hits)?;
        }
    } else if !is_sensitive(&absolute, options) {
        collect(
            &matcher,
            &absolute,
            &normalized(requested),
            per_file_cap,
            &mut hits,
        )?;
    }

    hits.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.line.cmp(&right.line))
    });
    Ok(assemble(&hits, options))
}

fn is_sensitive(path: &Path, options: &SearchOptions) -> bool {
    if options.sensitive_patterns.is_empty() {
        return false;
    }
    let resolved = crate::platform::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    crate::policy::matches_sensitive_pattern(&options.sensitive_patterns, &resolved)
}

fn assemble(hits: &[Hit], options: &SearchOptions) -> GrepOutcome {
    let lines = hits
        .iter()
        .map(|hit| format!("{}:{}:{}", hit.path, hit.line, hit.text))
        .collect::<Vec<_>>();
    let kept = lines.get(..options.limit).unwrap_or(&lines);
    let joined = kept.join("\n");
    let rendered = joined.chars().count();
    let was_truncated = lines.len() > options.limit || rendered > options.max_output_bytes;
    let matches = if rendered > options.max_output_bytes {
        joined.chars().take(options.max_output_bytes).collect()
    } else {
        joined
    };
    GrepOutcome {
        matches,
        match_count: kept.len(),
        was_truncated,
    }
}

fn collect(
    matcher: &grep_regex::RegexMatcher,
    path: &Path,
    display: &str,
    cap: usize,
    into: &mut Vec<Hit>,
) -> Result<(), WorkspaceError> {
    let mut found = 0_usize;
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(0))
        .build();
    let outcome = searcher.search_path(
        matcher,
        path,
        UTF8(|line, text| {
            found = found.saturating_add(1);
            into.push(Hit {
                path: display.to_owned(),
                line,
                text: text.strip_suffix('\n').unwrap_or(text).to_owned(),
            });
            Ok(found < cap)
        }),
    );
    let _ = outcome;
    Ok(())
}

fn exclusions(workspace: &Workspace, options: &SearchOptions) -> Vec<String> {
    let mut patterns = options
        .exclude_patterns
        .iter()
        .filter(|pattern| !pattern.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    if options.codeignore_file.is_empty() {
        return patterns;
    }
    let codeignore = workspace.root().join(&options.codeignore_file);
    if let Ok(content) = std::fs::read_to_string(&codeignore) {
        patterns.extend(
            content
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(str::to_owned),
        );
    }
    patterns
}

fn joined_display(requested: &str, inside: &Path) -> String {
    if inside.as_os_str().is_empty() {
        return normalized(requested);
    }
    let mut joined = requested.trim_end_matches(['/', '\\']).to_owned();
    joined.push('/');
    joined.push_str(&inside.to_string_lossy().replace('\\', "/"));
    joined
}

fn normalized(requested: &str) -> String {
    requested.replace('\\', "/")
}
