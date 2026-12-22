use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Number, Value, json};

use super::context::INSTRUCTION_FILE;
use super::edit::{EditOperation, apply_edit_operations};
use super::review::ReviewManager;
use super::tool_path;
use super::{
    BoundedRead, EditResult, MutationResult, ReadFileResult, SearchOptions, WARNING_TAG, Workspace,
    WriteFileResult, path_display, unified_diff,
};
use crate::platform::expand_home;
use crate::policy::{
    PolicyGuardedTool, RequirementResolver, ToolGuard, resolve_file_tool_permission,
};
use crate::process::ClientToolIo;
use crate::tools::config::SharedToolConfig;
use crate::tools::config::{GrepConfig, ReadFileConfig, ToolConfigResolver, WriteFileConfig};
use crate::tools::document::Document;
use crate::tools::{
    OwnedToolHandlerFuture, RegistrationOutcome, ToolError, ToolExecutionOutput, ToolHandler,
    ToolInvocation, ToolOutputSink, ToolRegistry, ToolSpec,
};

mod specs;

use specs::{
    EditArgs, GrepArgs, PathArgs, ReadFileArgs, WriteFileArgs, edit_spec, grep_spec, parsed,
    read_file_spec, write_file_spec,
};

type PermissionChain = fn(&'static str, &Path, &ToolGuard) -> Arc<RequirementResolver>;

pub struct WorkspaceTools {
    workspace: Arc<Workspace>,
    review: Arc<ReviewManager>,
    client_io: Option<ClientToolIo>,
}

impl WorkspaceTools {
    #[must_use]
    pub fn new(workspace: Arc<Workspace>, review: Arc<ReviewManager>) -> Self {
        Self {
            workspace,
            review,
            client_io: None,
        }
    }

    #[must_use]
    pub fn with_client_io(mut self, client_io: Option<ClientToolIo>) -> Self {
        self.client_io = client_io;
        self
    }

    pub fn register(
        &self,
        registry: &ToolRegistry,
        guard: &ToolGuard,
    ) -> Result<Vec<RegistrationOutcome>, ToolError> {
        let root = self.workspace.root().to_path_buf();
        let published: [(
            &'static str,
            ToolSpec,
            Arc<dyn ToolHandler>,
            PermissionChain,
        ); 4] = [
            (
                "read_file",
                read_file_spec(),
                read_handler(
                    self.workspace.clone(),
                    self.client_io.clone(),
                    guard.config.clone(),
                ),
                file_tool_permission::<ReadFileArgs>,
            ),
            (
                "grep",
                grep_spec(),
                grep_handler(self.workspace.clone(), guard.config.clone()),
                file_tool_permission::<GrepArgs>,
            ),
            (
                "edit",
                edit_spec(),
                edit_handler(
                    self.workspace.clone(),
                    self.review.clone(),
                    self.client_io.clone(),
                ),
                file_tool_permission::<EditArgs>,
            ),
            (
                "write_file",
                write_file_spec(),
                write_handler(
                    self.workspace.clone(),
                    self.review.clone(),
                    self.client_io.clone(),
                    guard.config.clone(),
                ),
                file_tool_permission::<WriteFileArgs>,
            ),
        ];
        published
            .into_iter()
            .map(|(name, spec, handler, permission)| {
                registry.register(
                    spec,
                    Arc::new(PolicyGuardedTool::new(
                        name,
                        guard.policy.clone(),
                        guard.approval.clone(),
                        permission(name, &root, guard),
                        handler,
                    )),
                )
            })
            .collect()
    }
}

fn read_handler(
    workspace: Arc<Workspace>,
    client: Option<ClientToolIo>,
    config: ToolConfigResolver,
) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &ToolInvocation, output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let workspace = workspace.clone();
            let client = client.clone();
            let settings: ReadFileConfig = config.view("read_file");
            let args = parsed::<ReadFileArgs>(invocation);
            Box::pin(async move {
                let ReadFileArgs {
                    file_path,
                    offset,
                    limit,
                } = args?;
                let path = tool_path_argument("file_path", file_path);
                let result = match delegated_read(&workspace, client.as_ref(), &path, offset, limit)
                    .await?
                {
                    Some(result) => result,
                    None => local_read(&workspace, &path, offset, limit, &settings)?,
                };
                if result.content.len() > settings.max_read_bytes {
                    return Err(ToolError::Execution(format!(
                        "the rendered output is {} bytes, over the {}-byte budget; narrow it \
                     with offset and limit",
                        result.content.len(),
                        settings.max_read_bytes
                    )));
                }
                let discovered = workspace
                    .undiscovered_instructions(&result.file_path)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                let model_text = match instruction_extra(&discovered) {
                    Some(extra) => {
                        output.emit(format!(
                            "discovered {}\n",
                            discovered
                                .iter()
                                .map(|(directory, _)| format!("{directory}/{INSTRUCTION_FILE}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))?;
                        format!("{}\n\n{extra}", result.model_text())
                    }
                    None => result.model_text(),
                };
                Ok(ToolExecutionOutput::new(model_text)
                    .displayed_as(json!({
                        "kind": "read",
                        "path": result.file_path,
                        "discovered": discovered
                            .iter()
                            .map(|(directory, _)| directory.clone())
                            .collect::<Vec<_>>(),
                    }))
                    .typed(
                        serde_json::to_value(&result)
                            .map_err(|error| ToolError::InvalidResult(error.to_string()))?,
                    ))
            })
        },
    )
}

fn grep_handler(workspace: Arc<Workspace>, config: ToolConfigResolver) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let workspace = workspace.clone();
            let settings: GrepConfig = config.view("grep");
            let args = parsed::<GrepArgs>(invocation);
            Box::pin(async move {
                let GrepArgs {
                    pattern,
                    path,
                    max_matches,
                    use_default_ignore,
                } = args?;
                let path = tool_path_argument("path", path);
                let requested = max_matches
                    .as_ref()
                    .and_then(Number::as_u64)
                    .and_then(|limit| usize::try_from(limit).ok());
                let options = SearchOptions::from_config(&settings, requested, use_default_ignore);
                let outcome = workspace
                    .search(&pattern, &path, &options)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                let projected = json!({
                    "matches": outcome.matches,
                    "match_count": outcome.match_count,
                    "was_truncated": outcome.was_truncated,
                    "parsed_matches": parsed_matches(&outcome.matches, workspace.root()),
                });
                Ok(Document::new()
                    .field("matches", outcome.matches)
                    .field("match_count", outcome.match_count)
                    .field("pattern", pattern)
                    .field("was_truncated", outcome.was_truncated)
                    .into_output(json!({"kind": "search", "matches": outcome.match_count}))
                    .projected(projected))
            })
        },
    )
}

fn parsed_matches(matches: &str, base: &Path) -> Vec<Value> {
    matches
        .lines()
        .filter_map(|line| parsed_match(line, base))
        .collect()
}

fn parsed_match(raw: &str, base: &Path) -> Option<Value> {
    let mut parts = raw.splitn(4, ':');
    let first = parts.next()?;
    let second = parts.next()?;
    let third = parts.next();
    let drive_letter =
        first.chars().count() == 1 && first.chars().all(char::is_alphabetic) && third.is_some();
    let (path, line) = if drive_letter {
        (format!("{first}:{second}"), third.unwrap_or_default())
    } else {
        (first.to_owned(), second)
    };
    let line = if line.is_empty() {
        None
    } else {
        line.parse::<i64>().ok()
    };
    Some(json!({ "path": anchored_match_path(base, &path), "line": line }))
}

fn anchored_match_path(base: &Path, printed: &str) -> String {
    use std::path::Component;

    let joined = base.join(printed);
    let mut resolved = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved.to_string_lossy().into_owned()
}

fn edit_handler(
    workspace: Arc<Workspace>,
    review: Arc<ReviewManager>,
    client: Option<ClientToolIo>,
) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let review = review.clone();
            let client = client.clone();
            let workspace = workspace.clone();
            let args = parsed::<EditArgs>(invocation);
            Box::pin(async move {
                let EditArgs {
                    file_path,
                    old_string: old_text,
                    new_string: new_text,
                    replace_all,
                } = args?;
                let path = tool_path_argument("file_path", file_path);
                if path.trim().is_empty() {
                    return Err(ToolError::Execution(
                        "edit file_path cannot be empty".to_owned(),
                    ));
                }
                review
                    .capture_before_mutation(&path)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                if old_text.is_empty() {
                    return Err(ToolError::Execution(
                        "edit old_string cannot be empty; write_file creates a new file".to_owned(),
                    ));
                }
                if old_text == new_text {
                    return Err(ToolError::Execution(
                        "edit old_string and new_string are identical, so there is nothing to \
                     change"
                            .to_owned(),
                    ));
                }
                let operations = [EditOperation {
                    old_text: old_text.clone(),
                    new_text: new_text.clone(),
                    replace_all,
                }];
                let mutation =
                    match delegated_edit(&workspace, client.as_ref(), &path, &operations).await? {
                        Some(result) => result,
                        None => review
                            .edit(&path, &operations)
                            .map_err(|error| ToolError::Execution(error.to_string()))?,
                    };
                let result = EditResult {
                    file: workspace.absolute_display(Path::new(&mutation.path)),
                    message: edit_message(replace_all),
                    old_string: old_text,
                    new_string: new_text,
                };
                let occurrences = if mutation.occurrences.is_empty() {
                    vec![json!({
                        "start_line": Value::Null,
                        "old_text": result.old_string,
                        "new_text": result.new_string,
                    })]
                } else {
                    mutation
                        .occurrences
                        .iter()
                        .map(|occurrence| {
                            json!({
                                "start_line": occurrence.start_line,
                                "old_text": occurrence.old_text,
                                "new_text": occurrence.new_text,
                            })
                        })
                        .collect()
                };
                let projected = json!({
                    "file": result.file,
                    "old_string": result.old_string,
                    "new_string": result.new_string,
                    "occurrences": occurrences,
                });
                Ok(ToolExecutionOutput::new(result.model_text())
                    .displayed_as(json!({
                        "kind": "diff",
                        "path": result.file,
                        "diff": mutation.diff,
                    }))
                    .typed(
                        serde_json::to_value(&result)
                            .map_err(|error| ToolError::InvalidResult(error.to_string()))?,
                    )
                    .projected(projected))
            })
        },
    )
}

fn write_handler(
    workspace: Arc<Workspace>,
    review: Arc<ReviewManager>,
    client: Option<ClientToolIo>,
    config: ToolConfigResolver,
) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let review = review.clone();
            let client = client.clone();
            let workspace = workspace.clone();
            let settings: WriteFileConfig = config.view("write_file");
            let args = parsed::<WriteFileArgs>(invocation);
            Box::pin(async move {
                let WriteFileArgs { file_path, content } = args?;
                let path = tool_path_argument("file_path", file_path);
                if path.trim().is_empty() {
                    return Err(ToolError::Execution(
                        "write_file file_path cannot be empty".to_owned(),
                    ));
                }
                review
                    .capture_before_mutation(&path)
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                if content.len() > settings.max_write_bytes {
                    return Err(ToolError::Execution(format!(
                        "the content is {} bytes, exceeding the {}-byte write budget",
                        content.len(),
                        settings.max_write_bytes
                    )));
                }
                if workspace.exists_at(&path) {
                    return Err(ToolError::Execution(format!(
                        "`{path}` already exists; use edit to modify it"
                    )));
                }
                if !settings.create_parent_dirs
                    && let Some(missing) = missing_parent(&workspace, &path)
                {
                    return Err(ToolError::Execution(format!(
                        "the parent directory `{missing}` does not exist and \
                 create_parent_dirs is off"
                    )));
                }
                let mutation =
                    match delegated_write(&workspace, client.as_ref(), &path, &content).await? {
                        Some(result) => result,
                        None => review
                            .write(&path, content.as_bytes())
                            .map_err(|error| ToolError::Execution(error.to_string()))?,
                    };
                let result = WriteFileResult {
                    file_path: workspace.absolute_display(Path::new(&mutation.path)),
                    bytes_written: content.len(),
                    content,
                };
                Ok(ToolExecutionOutput::new(result.model_text())
                    .displayed_as(json!({
                        "kind": "write",
                        "path": result.file_path,
                        "diff": mutation.diff,
                    }))
                    .typed(
                        serde_json::to_value(&result)
                            .map_err(|error| ToolError::InvalidResult(error.to_string()))?,
                    ))
            })
        },
    )
}

fn file_tool_permission<A: PathArgs>(
    tool: &'static str,
    root: &Path,
    guard: &ToolGuard,
) -> Arc<RequirementResolver> {
    let root = root.to_path_buf();
    let config = guard.config.clone();
    let scratchpad = guard.scratchpad.clone();
    Arc::new(move |invocation: &ToolInvocation| {
        let requested = tool_path::normalized(A::ARGUMENT, parsed::<A>(invocation)?.path())?;
        if requested.is_empty() && !A::EMPTY_IS_ROOT {
            return Err(ToolError::Execution(format!(
                "{tool} {} is missing",
                A::ARGUMENT
            )));
        }
        let path = if requested.is_empty() {
            root.clone()
        } else {
            root.join(expand_home(Path::new(&requested)))
        };
        let settings: SharedToolConfig = config.view(tool);
        Ok(resolve_file_tool_permission(
            &path,
            tool,
            &settings,
            scratchpad.as_deref(),
        ))
    })
}

fn tool_path_argument(argument: &str, raw: String) -> String {
    tool_path::normalized(argument, &raw).unwrap_or(raw)
}

fn missing_parent(workspace: &Workspace, path: &str) -> Option<String> {
    let relative = workspace.located(Path::new(path), false).ok()?;
    let parent = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())?;
    if workspace.root().join(parent).is_dir() {
        return None;
    }
    Some(path_display(parent))
}

fn delegated_path(
    workspace: &Workspace,
    path: &str,
    must_exist: bool,
) -> Result<(PathBuf, String), ToolError> {
    let relative = workspace
        .located(Path::new(path), must_exist)
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    let display = path_display(&relative);
    Ok((workspace.root().join(relative), display))
}

async fn delegated_read(
    workspace: &Workspace,
    client: Option<&ClientToolIo>,
    path: &str,
    offset: Option<usize>,
    limit: usize,
) -> Result<Option<ReadFileResult>, ToolError> {
    let Some(client) = client.filter(|client| client.supports_read()) else {
        return Ok(None);
    };
    let (absolute, _) = delegated_path(workspace, path, true)?;
    let display = absolute.to_string_lossy().replace('\\', "/");
    let start = offset.unwrap_or(1).max(1);
    let line_limit = limit.min(workspace.max_lines);
    let content = client
        .read_text_file(
            &absolute.to_string_lossy(),
            u64::try_from(start).ok(),
            u64::try_from(line_limit.saturating_add(1)).ok(),
        )
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    let mut cut = workspace.max_read_bytes.min(content.len());
    while cut > 0 && !content.is_char_boundary(cut) {
        cut = cut.saturating_sub(1);
    }
    let byte_truncated = cut < content.len();
    let all_lines = content
        .get(..cut)
        .unwrap_or_default()
        .lines()
        .collect::<Vec<_>>();
    let selected = all_lines
        .iter()
        .take(line_limit)
        .map(|line| (*line).to_owned())
        .collect::<Vec<_>>();
    let was_truncated = byte_truncated || all_lines.len() > line_limit;
    let total_lines = (content.is_empty() && start == 1).then_some(0);
    Ok(Some(build_read_result(
        display,
        BoundedRead {
            lines: selected,
            total_lines,
            was_truncated,
        },
        offset,
        limit,
    )))
}

async fn delegated_write(
    workspace: &Workspace,
    client: Option<&ClientToolIo>,
    path: &str,
    content: &str,
) -> Result<Option<MutationResult>, ToolError> {
    let Some(client) = client.filter(|client| client.supports_write()) else {
        return Ok(None);
    };
    let (absolute, display) = delegated_path(workspace, path, false)?;
    client
        .write_text_file(&absolute.to_string_lossy(), content)
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    Ok(Some(MutationResult {
        path: display,
        bytes_written: content.len(),
        files_changed: 1,
        diff: unified_diff("", content),
        occurrences: Vec::new(),
    }))
}

async fn delegated_edit(
    workspace: &Workspace,
    client: Option<&ClientToolIo>,
    path: &str,
    operations: &[EditOperation],
) -> Result<Option<MutationResult>, ToolError> {
    let Some(client) = client.filter(|client| client.supports_read() && client.supports_write())
    else {
        return Ok(None);
    };
    let (absolute, display) = delegated_path(workspace, path, true)?;
    let absolute = absolute.to_string_lossy().into_owned();
    let original = client
        .read_text_file(&absolute, None, None)
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    let edited = apply_edit_operations(Path::new(&display), &original, operations)
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    let updated = edited.text;
    if updated != original {
        client
            .write_text_file(&absolute, &updated)
            .await
            .map_err(|error| ToolError::Execution(error.to_string()))?;
    }
    Ok(Some(MutationResult {
        path: display,
        bytes_written: updated.len(),
        files_changed: 1,
        diff: unified_diff(&original, &updated),
        occurrences: edited.occurrences,
    }))
}

fn local_read(
    workspace: &Workspace,
    path: &str,
    offset: Option<usize>,
    limit: usize,
    settings: &ReadFileConfig,
) -> Result<ReadFileResult, ToolError> {
    if path.trim().is_empty() {
        return Err(ToolError::Execution(
            "read_file file_path cannot be empty".to_owned(),
        ));
    }
    let relative = workspace
        .located(Path::new(path), false)
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    let display = workspace.absolute_display(&relative);
    if !workspace.exists(&relative) {
        return Err(ToolError::Execution(format!(
            "no file exists at `{display}`"
        )));
    }
    if workspace.is_directory(&relative) {
        return Err(ToolError::Execution(format!(
            "`{display}` is a directory, not a file"
        )));
    }
    let start = offset.unwrap_or(1).max(1);
    let read = workspace
        .read_lines_bounded(&relative, start, limit, settings.max_read_bytes)
        .map_err(|error| ToolError::Execution(error.to_string()))?;
    Ok(build_read_result(display, read, offset, limit))
}

fn build_read_result(
    file_path: String,
    read: BoundedRead,
    offset: Option<usize>,
    limit: usize,
) -> ReadFileResult {
    let start = offset.unwrap_or(1).max(1);
    let content = if read.lines.is_empty() {
        match read.total_lines {
            Some(0) => warning("this file exists and holds no content".to_owned()),
            Some(total) => warning(format!(
                "this file holds {total} lines, which stops short of the requested offset {start}"
            )),
            None => warning(format!("no content was returned for offset {start}")),
        }
    } else {
        read.lines
            .iter()
            .enumerate()
            .map(|(index, line)| format!("{:>9}\u{2192}{line}", start.saturating_add(index)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    ReadFileResult {
        file_path,
        content,
        num_lines: read.lines.len(),
        start_line: start,
        requested_offset: offset,
        requested_limit: limit,
        total_lines: read.total_lines,
        was_truncated: read.was_truncated,
    }
}

fn warning(message: String) -> String {
    format!("<{WARNING_TAG}>{message}</{WARNING_TAG}>")
}

fn instruction_extra(discovered: &[(String, String)]) -> Option<String> {
    if discovered.is_empty() {
        return None;
    }
    let sections = discovered
        .iter()
        .map(|(directory, content)| {
            format!(
                "Instructions from {directory}/{INSTRUCTION_FILE}, which apply to this \
                 directory:\n\n{content}"
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(format!("<{WARNING_TAG}>\n{sections}\n</{WARNING_TAG}>"))
}

fn edit_message(replace_all: bool) -> String {
    if replace_all {
        "the file was updated and every occurrence was replaced".to_owned()
    } else {
        "the file was updated".to_owned()
    }
}
