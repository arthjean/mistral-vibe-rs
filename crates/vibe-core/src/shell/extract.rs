use std::cell::RefCell;
use std::collections::BTreeSet;

use tree_sitter::{Node, Parser};

use super::command_policy::has_option_guardrails;
use super::lexer::whitespace_words;
use crate::policy::arity::known_session_pattern_arity;

const SEGMENT_KINDS: [&str; 6] = [
    "command_name",
    "number",
    "word",
    "string",
    "raw_string",
    "concatenation",
];

pub const REDIRECT_MARKER: &str = "<redirect>";

const REDIRECTED_STATEMENT: &str = "redirected_statement";

const REDIRECT_VALUE_KINDS: [&str; 5] = ["word", "number", "string", "raw_string", "concatenation"];

const OPAQUE_ARGUMENT_COMMANDS: [&str; 3] = [".", "env", "source"];

const MAX_DEPTH: usize = 512;

thread_local! {
    static PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
}

#[must_use]
pub fn extract_commands(command: &str) -> Vec<String> {
    analyze_text(command).parts
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TextAnalysis {
    pub(crate) parts: Vec<String>,
    pub(crate) reasons: BTreeSet<String>,
    pub(crate) invalidates_scope: bool,
}

impl TextAnalysis {
    pub(crate) fn requires_approval(&self) -> bool {
        !self.reasons.is_empty()
    }

    pub(crate) fn approval_label(&self) -> String {
        format!(
            "shell text that needs approval as written ({})",
            self.reasons.iter().cloned().collect::<Vec<_>>().join(", ")
        )
    }
}

pub(crate) fn analyze_text(command: &str) -> TextAnalysis {
    let mut analysis = TextAnalysis::default();
    if command.contains("\\\n") {
        analysis.reasons.insert("a line continuation".to_owned());
        analysis.invalidates_scope = true;
    }
    PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut parser = Parser::new();
            if parser
                .set_language(&tree_sitter_bash::LANGUAGE.into())
                .is_err()
            {
                return;
            }
            *slot = Some(parser);
        }
        let Some(parser) = slot.as_mut() else {
            return;
        };
        let Some(tree) = parser.parse(command, None) else {
            return;
        };
        let source = command.as_bytes();
        if tree.root_node().has_error() {
            analysis.reasons.insert("a parse error".to_owned());
            analysis.invalidates_scope = true;
        }
        let mut stack = vec![(tree.root_node(), 0_usize)];
        while let Some((node, depth)) = stack.pop() {
            visit(node, source, &mut analysis);
            if depth >= MAX_DEPTH {
                continue;
            }
            for index in (0..node.child_count()).rev() {
                if let Some(child) = node.child(index) {
                    stack.push((child, depth + 1));
                }
            }
        }
    });
    analysis
}

fn visit(node: Node<'_>, source: &[u8], analysis: &mut TextAnalysis) {
    if let Some(reason) = node_reason(node, source) {
        analysis.reasons.insert(reason);
    }
    match node.kind() {
        "variable_assignment" | "function_definition" => analysis.invalidates_scope = true,
        "heredoc_redirect" | "herestring_redirect" => analysis.invalidates_scope = true,
        "file_redirect" if file_redirect_reason(node, source).is_some() => {
            analysis.invalidates_scope = true;
        }
        "command" => {
            let read = read_command(node, source);
            analysis.reasons.extend(read.reasons);
            analysis.invalidates_scope |= read.invalidates_scope;
            if !read.text.is_empty() {
                analysis.parts.push(read.text);
            }
        }
        _ => {}
    }
}

fn text_of<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or_default()
}

fn node_reason(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() == "file_redirect" {
        return file_redirect_reason(node, source);
    }
    if let Some(reason) = fixed_reason(node.kind()) {
        return Some(reason.to_owned());
    }
    if let Some(reason) = zsh_node_reason(node, source) {
        return Some(reason.to_owned());
    }
    let brace = node.kind() == "concatenation"
        && children(node)
            .any(|child| child.kind() == "word" && matches!(text_of(child, source), "{" | "}"));
    brace.then(|| "a brace expansion".to_owned())
}

fn fixed_reason(kind: &str) -> Option<&'static str> {
    dynamic_reason(kind).or(match kind {
        "heredoc_redirect" | "herestring_redirect" => Some("a redirect"),
        "case_statement" => Some("a case statement"),
        "compound_statement" => Some("a command group"),
        "c_style_for_statement" | "for_statement" | "while_statement" => Some("a loop"),
        "function_definition" => Some("a function definition"),
        "if_statement" => Some("a conditional"),
        "subshell" => Some("a subshell"),
        "test_command" => Some("a test expression"),
        "&" => Some("a background job"),
        _ => None,
    })
}

fn dynamic_reason(kind: &str) -> Option<&'static str> {
    match kind {
        "ansi_c_string" => Some("ANSI-C quoting"),
        "arithmetic_expansion" => Some("an arithmetic expansion"),
        "brace_expression" => Some("a brace expansion"),
        "command_substitution" => Some("a command substitution"),
        "expansion" => Some("a parameter expansion"),
        "process_substitution" => Some("a process substitution"),
        "simple_expansion" => Some("a variable reference"),
        "variable_assignment" => Some("an environment assignment"),
        _ => None,
    }
}

fn file_redirect_reason(node: Node<'_>, source: &[u8]) -> Option<String> {
    let reason = || Some("a redirect".to_owned());
    let Some(target) = children(node)
        .filter(|child| REDIRECT_VALUE_KINDS.contains(&child.kind()))
        .last()
    else {
        return reason();
    };
    let only_duplication = children(node)
        .filter(|child| {
            !REDIRECT_VALUE_KINDS.contains(&child.kind()) && child.kind() != "file_descriptor"
        })
        .all(|child| matches!(child.kind(), ">&" | "<&"));
    if only_duplication && target.kind() == "number" {
        return None;
    }
    if text_of(target, source) == "/dev/null" {
        return None;
    }
    reason()
}

fn zsh_word_reason(value: &str) -> Option<&'static str> {
    if value.starts_with('=') {
        return Some("a zsh `=` expansion");
    }
    if value.contains("==") {
        return Some("a zsh `==` expansion");
    }
    if value.starts_with('~') && !(value == "~" || value.starts_with("~/")) {
        return Some("a named-directory expansion");
    }
    if value.contains("***") {
        return Some("a zsh `***` glob");
    }
    None
}

fn zsh_node_reason(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    if !matches!(node.kind(), "command_name" | "word") {
        return None;
    }
    zsh_word_reason(text_of(node, source))
}

fn children<'tree>(node: Node<'tree>) -> impl Iterator<Item = Node<'tree>> {
    (0..node.child_count()).filter_map(move |index| node.child(index))
}

fn contains_dynamic(node: Node<'_>) -> bool {
    dynamic_reason(node.kind()).is_some() || children(node).any(contains_dynamic)
}

struct CommandRead {
    text: String,
    reasons: BTreeSet<String>,
    invalidates_scope: bool,
}

fn read_command(node: Node<'_>, source: &[u8]) -> CommandRead {
    let mut parts: Vec<String> = Vec::new();
    let mut reasons = BTreeSet::new();
    let mut invalidates_scope = false;
    let mut first_unreadable = None;
    for child in children(node) {
        if child.kind() == "variable_assignment" {
            continue;
        }
        let index = whitespace_words(&parts.join(" ")).len();
        let unreadable =
            if SEGMENT_KINDS.contains(&child.kind()) && zsh_node_reason(child, source).is_none() {
                parts.push(text_of(child, source).to_owned());
                contains_dynamic(child)
            } else {
                if child.kind() == "ansi_c_string" {
                    parts.push(text_of(child, source).to_owned());
                } else if dynamic_reason(child.kind()).is_none()
                    && zsh_node_reason(child, source).is_none()
                {
                    reasons.insert(format!(
                        "syntax the policy does not model ({})",
                        child.kind()
                    ));
                    invalidates_scope = true;
                }
                true
            };
        if unreadable && first_unreadable.is_none() {
            first_unreadable = Some(index);
        }
    }
    if let Some(index) = first_unreadable
        && !identity_survives(&parts, index)
    {
        invalidates_scope = true;
    }
    if !parts.is_empty()
        && node
            .parent()
            .is_some_and(|parent| parent.kind() == REDIRECTED_STATEMENT)
    {
        parts.push(REDIRECT_MARKER.to_owned());
    }
    CommandRead {
        text: parts.join(" "),
        reasons,
        invalidates_scope,
    }
}

fn identity_survives(parts: &[String], first_unreadable: usize) -> bool {
    let tokens = whitespace_words(&parts.join(" "));
    let Some(first) = tokens.first() else {
        return false;
    };
    if OPAQUE_ARGUMENT_COMMANDS.contains(&first.as_str()) || has_option_guardrails(&tokens) {
        return false;
    }
    let Some(arity) = known_session_pattern_arity(&tokens) else {
        return false;
    };
    if tokens
        .iter()
        .take(arity)
        .any(|token| token.contains(['"', '\'']))
    {
        return false;
    }
    first_unreadable >= arity
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_segment_is_its_words_joined_by_single_spaces() {
        assert_eq!(extract_commands("ls    -la"), vec!["ls -la".to_owned()]);
        assert_eq!(
            extract_commands("echo 'hello world'"),
            vec!["echo 'hello world'".to_owned()]
        );
        assert_eq!(
            extract_commands("git config user.name"),
            vec!["git config user.name".to_owned()]
        );
    }

    #[test]
    fn a_redirected_command_carries_the_marker() {
        assert_eq!(
            extract_commands("python3 <<'EOF'\nprint(1)\nEOF"),
            vec![format!("python3 {REDIRECT_MARKER}")]
        );
        assert_eq!(
            extract_commands("cat file.txt > out.txt"),
            vec![format!("cat file.txt {REDIRECT_MARKER}")]
        );
        assert_eq!(
            extract_commands("wc -l < input.txt"),
            vec![format!("wc -l {REDIRECT_MARKER}")]
        );
    }

    #[test]
    fn every_chain_segment_is_extracted_separately() {
        for chain in [
            "cat README.md && rm -rf build",
            "cat README.md || rm -rf build",
            "cat README.md ; rm -rf build",
            "cat README.md | rm -rf build",
        ] {
            assert_eq!(
                extract_commands(chain),
                vec!["cat README.md".to_owned(), "rm -rf build".to_owned()],
                "`{chain}` is not split per segment"
            );
        }
    }

    #[test]
    fn text_without_a_command_extracts_to_nothing() {
        assert!(extract_commands("").is_empty());
        assert!(extract_commands("   ").is_empty());
        assert!(extract_commands("# only a comment").is_empty());
    }

    #[test]
    fn a_64_kb_command_parses_within_the_budget() {
        let command = format!("ls {}", "a".repeat(64 * 1024));
        let _ = extract_commands("ls");
        let started = std::time::Instant::now();
        let segments = extract_commands(&command);
        let elapsed = started.elapsed();
        assert_eq!(segments.len(), 1);
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "parsing 64 KB took {elapsed:?}"
        );
    }
}
