use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::matching::NameFilter;
use crate::schema::ObjectSchema;
use crate::tools::descriptions::{
    DescriptionSource, DirectoryDescriptions, SearchInputs, prompts_dir, read_overrides,
    search_paths,
};
use crate::tools::{
    OwnedToolHandlerFuture, ToolAvailability, ToolExecutionOutput, ToolInvocation, ToolOutputSink,
    ToolPresentationKind, ToolRegistry, ToolSource, ToolSpec,
};

fn write_description(tools: &Path, stem: &str, text: &str) {
    let prompts = tools.join("prompts");
    fs::create_dir_all(&prompts).expect("the prompts directory is writable");
    fs::write(prompts.join(format!("{stem}.md")), text).expect("the description is writable");
}

fn resolved(path: &Path) -> PathBuf {
    crate::platform::canonicalize(path).expect("the directory exists")
}

struct Tree {
    _temporary: tempfile::TempDir,
    root: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let temporary = tempfile::tempdir().expect("a temporary tree");
        let root = crate::platform::canonicalize(temporary.path()).expect("the tree resolves");
        for relative in ["project/.vibe/tools", "home/tools", "extra", "module"] {
            fs::create_dir_all(root.join(relative)).expect("the tree is writable");
        }
        fs::write(root.join("module/custom.py"), "# a tool module\n")
            .expect("the module is writable");
        Self {
            _temporary: temporary,
            root,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn search(&self, configured: &[&str]) -> Vec<PathBuf> {
        self.search_from(&self.root, configured)
    }

    fn search_from(&self, working_directory: &Path, configured: &[&str]) -> Vec<PathBuf> {
        let configured: Vec<String> = configured.iter().map(|entry| (*entry).to_owned()).collect();
        search_paths(&SearchInputs {
            configured: &configured,
            projects: &[self.path("project/.vibe/tools")],
            user: &[self.path("home/tools")],
            user_home: Some(&self.root),
            working_directory,
        })
    }
}

#[test]
fn search_paths_follow_the_reference_order() {
    let tree = Tree::new();
    assert_eq!(
        tree.search(&["extra", "module/custom.py"]),
        vec![
            resolved(&tree.path("extra")),
            resolved(&tree.path("module/custom.py")),
            resolved(&tree.path("project/.vibe/tools")),
            resolved(&tree.path("home/tools")),
        ]
    );
}

#[test]
fn a_directory_named_twice_is_read_once_at_its_first_position() {
    let tree = Tree::new();
    let paths = tree.search(&["./project/.vibe/tools", "extra"]);
    assert_eq!(
        paths,
        vec![
            resolved(&tree.path("project/.vibe/tools")),
            resolved(&tree.path("extra")),
            resolved(&tree.path("home/tools")),
        ]
    );
}

#[test]
fn a_disabled_user_source_contributes_no_user_directory() {
    let tree = Tree::new();
    let paths = search_paths(&SearchInputs {
        configured: &[],
        projects: &[tree.path("project/.vibe/tools")],
        user: &[],
        user_home: Some(&tree.root),
        working_directory: &tree.path("project"),
    });
    assert_eq!(paths, vec![resolved(&tree.path("project/.vibe/tools"))]);
}

#[test]
fn an_entry_that_cannot_be_canonicalized_is_matched_as_written() {
    let tree = Tree::new();
    let paths = tree.search(&["absent", "extra"]);
    assert_eq!(
        paths,
        vec![
            tree.path("absent"),
            resolved(&tree.path("extra")),
            resolved(&tree.path("project/.vibe/tools")),
            resolved(&tree.path("home/tools")),
        ]
    );
    assert_eq!(prompts_dir(&tree.path("absent")), None);
    write_description(&tree.path("extra"), "read_file", "from the extra directory");
    assert_eq!(
        read_overrides(&paths).get("read_file").map(String::as_str),
        Some("from the extra directory")
    );
}

#[test]
fn a_module_entry_is_read_through_its_sibling_prompts_directory() {
    let tree = Tree::new();
    assert_eq!(
        prompts_dir(&tree.path("module/custom.py")),
        Some(tree.path("module/prompts"))
    );
    write_description(&tree.path("module"), "read_file", "from the module sibling");
    assert_eq!(
        read_overrides(&[tree.path("module/custom.py")])
            .get("read_file")
            .map(String::as_str),
        Some("from the module sibling")
    );
}

#[test]
fn a_relative_entry_resolves_against_the_session_working_directory() {
    let tree = Tree::new();
    fs::create_dir_all(tree.path("project/tools")).expect("the session tools directory");
    let paths = tree.search_from(&tree.path("project"), &["./tools"]);
    assert_eq!(paths.first(), Some(&resolved(&tree.path("project/tools"))));
    let process = std::env::current_dir().expect("a process directory");
    assert!(!tree.path("project").starts_with(&process));
}

#[test]
fn a_home_relative_entry_expands_to_the_operator_home() {
    let tree = Tree::new();
    let paths = tree.search(&["~/extra"]);
    assert_eq!(paths.first(), Some(&resolved(&tree.path("extra"))));
}

fn registry(names: &[(&str, ToolSource)]) -> ToolRegistry {
    let registry = ToolRegistry::default();
    for (name, source) in names {
        registry
            .register(
                ToolSpec {
                    name: (*name).to_owned(),
                    description: format!("compiled description of {name}"),
                    input_schema: ObjectSchema::new().build(),
                    output_schema: None,
                    config: Value::Null,
                    state: Value::Null,
                    availability: ToolAvailability::Available,
                    presentation: ToolPresentationKind::Generic,
                    source: *source,
                    selection_priority: 0,
                },
                Arc::new(
                    |_invocation: &ToolInvocation,
                     _output: ToolOutputSink|
                     -> OwnedToolHandlerFuture {
                        Box::pin(async { Ok(ToolExecutionOutput::text("fixture")) })
                    },
                ),
            )
            .expect("the fixture tool registers");
    }
    registry
}

fn published(registry: &ToolRegistry) -> BTreeMap<String, String> {
    registry
        .available(None, &NameFilter::default())
        .into_iter()
        .map(|spec| (spec.name, spec.description))
        .collect()
}

#[test]
fn a_written_description_replaces_the_published_one_and_the_later_path_wins() {
    let tree = Tree::new();
    write_description(
        &tree.path("extra"),
        "read_file",
        "read a file, as configured",
    );
    write_description(&tree.path("extra"), "grep", "search, as configured");
    write_description(&tree.path("extra"), "weather", "no tool answers to this");
    write_description(
        &tree.path("home/tools"),
        "read_file",
        "read a file, per user",
    );

    let registry = registry(&[
        ("read_file", ToolSource::BuiltIn),
        ("grep", ToolSource::BuiltIn),
    ]);
    registry.set_descriptions(Arc::new(DirectoryDescriptions::new(
        tree.search(&["extra"]),
    )));

    assert_eq!(
        published(&registry),
        BTreeMap::from([
            ("read_file".to_owned(), "read a file, per user".to_owned()),
            ("grep".to_owned(), "search, as configured".to_owned()),
        ])
    );
}

#[test]
fn a_blank_description_file_leaves_the_tool_its_own_description() {
    let tree = Tree::new();
    write_description(&tree.path("extra"), "read_file", "   \n\t\n");
    let registry = registry(&[("read_file", ToolSource::BuiltIn)]);
    registry.set_descriptions(Arc::new(DirectoryDescriptions::new(
        tree.search(&["extra"]),
    )));
    assert_eq!(
        published(&registry).get("read_file").map(String::as_str),
        Some("compiled description of read_file")
    );
}

#[test]
fn an_unreadable_description_file_leaves_the_tool_its_own_description() {
    let tree = Tree::new();
    write_description(&tree.path("extra"), "grep", "search, as configured");
    fs::create_dir_all(tree.path("extra/prompts/read_file.md")).expect("the obstruction is made");
    let registry = registry(&[
        ("read_file", ToolSource::BuiltIn),
        ("grep", ToolSource::BuiltIn),
    ]);
    registry.set_descriptions(Arc::new(DirectoryDescriptions::new(
        tree.search(&["extra"]),
    )));
    assert_eq!(
        published(&registry),
        BTreeMap::from([
            (
                "read_file".to_owned(),
                "compiled description of read_file".to_owned()
            ),
            ("grep".to_owned(), "search, as configured".to_owned()),
        ])
    );
}

#[test]
fn a_remote_tool_is_redescribed_by_its_published_name() {
    let tree = Tree::new();
    write_description(
        &tree.path("extra"),
        "fixture_probe",
        "the remote tool, redescribed",
    );
    let registry = registry(&[("fixture_probe", ToolSource::Mcp)]);
    registry.set_descriptions(Arc::new(DirectoryDescriptions::new(
        tree.search(&["extra"]),
    )));
    assert_eq!(
        published(&registry)
            .get("fixture_probe")
            .map(String::as_str),
        Some("the remote tool, redescribed")
    );
}

#[test]
fn a_description_written_mid_session_reaches_the_next_publication() {
    let tree = Tree::new();
    let registry = registry(&[("read_file", ToolSource::BuiltIn)]);
    registry.set_descriptions(Arc::new(DirectoryDescriptions::new(
        tree.search(&["extra"]),
    )));
    assert_eq!(
        published(&registry).get("read_file").map(String::as_str),
        Some("compiled description of read_file")
    );

    write_description(&tree.path("extra"), "read_file", "written mid-session");
    assert_eq!(
        published(&registry).get("read_file").map(String::as_str),
        Some("written mid-session")
    );
}

#[test]
fn fifty_description_files_resolve_under_the_five_millisecond_bound() {
    let tree = Tree::new();
    for index in 0..50 {
        write_description(
            &tree.path("extra"),
            &format!("tool_{index:02}"),
            "a description an operator wrote for this tool",
        );
    }
    let source = DirectoryDescriptions::new(tree.search(&["extra"]));
    assert_eq!(source.overrides().len(), 50);

    let mut samples: Vec<std::time::Duration> = (0..9)
        .map(|_| {
            let start = std::time::Instant::now();
            let overrides = source.overrides();
            let elapsed = start.elapsed();
            assert_eq!(overrides.len(), 50);
            elapsed
        })
        .collect();
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    assert!(
        median < std::time::Duration::from_millis(5),
        "resolving 50 description files took {median:?}, above the 5 ms bound"
    );
}
