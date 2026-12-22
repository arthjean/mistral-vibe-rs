use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

const DOTENV_FILE: &str = ".env";

#[must_use]
pub fn global_env_file(vibe_home: &Path) -> std::path::PathBuf {
    vibe_home.join(DOTENV_FILE)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DotenvValues {
    values: BTreeMap<String, String>,
}

impl DotenvValues {
    #[must_use]
    pub fn global(vibe_home: &Path) -> Self {
        Self::load(&global_env_file(vibe_home))
    }

    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(contents) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&contents)
    }

    #[must_use]
    pub fn parse(contents: &str) -> Self {
        let mut expanded: BTreeMap<String, Option<String>> = BTreeMap::new();
        for (key, value) in bindings(contents) {
            let value = value.map(|value| interpolate(&value, &expanded));
            expanded.insert(key, value);
        }
        let values = expanded
            .into_iter()
            .filter_map(|(key, value)| Some((key, value.filter(|value| !value.is_empty())?)))
            .collect();
        Self { values }
    }

    #[must_use]
    pub fn variable(&self, name: &str) -> Option<String> {
        resolve(std::env::var(name).ok(), self.values.get(name))
    }

    #[must_use]
    pub fn file_variable(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    #[must_use]
    pub fn environment(&self) -> BTreeMap<String, String> {
        let mut merged = self.values.clone();
        for (key, value) in crate::platform::unicode_vars() {
            if !value.is_empty() {
                merged.insert(key, value);
            }
        }
        merged
    }
}

static INHERITED: OnceLock<BTreeMap<String, String>> = OnceLock::new();

impl DotenvValues {
    pub fn publish_to_children(&self) {
        let _ = INHERITED.set(self.values.clone());
    }
}

#[must_use]
pub fn inherited_by_children() -> Vec<(String, String)> {
    INHERITED
        .get()
        .into_iter()
        .flatten()
        .filter(|(key, _)| std::env::var(key).map_or(true, |value| value.is_empty()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

pub(super) fn resolve(process: Option<String>, file: Option<&String>) -> Option<String> {
    process
        .filter(|value| !value.is_empty())
        .or_else(|| file.cloned())
}

struct Grammar {
    multiline_whitespace: Regex,
    whitespace: Regex,
    export: Regex,
    single_quoted_key: Regex,
    unquoted_key: Regex,
    equal_sign: Regex,
    single_quoted_value: Regex,
    double_quoted_value: Regex,
    unquoted_value: Regex,
    comment: Regex,
    end_of_line: Regex,
    rest_of_line: Regex,
    trailing_comment: Regex,
    variable: Regex,
}

fn grammar() -> &'static Grammar {
    static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let compile = |pattern: &str| {
            Regex::new(pattern).unwrap_or_else(|_| unreachable!("dotenv pattern {pattern}"))
        };
        Grammar {
            multiline_whitespace: compile(r"^\s*"),
            whitespace: compile(r"^[^\S\r\n]*"),
            export: compile(r"^(?:export[^\S\r\n]+)?"),
            single_quoted_key: compile(r"^'([^']+)'"),
            unquoted_key: compile(r"^([^=#\s]+)"),
            equal_sign: compile(r"^=[^\S\r\n]*"),
            single_quoted_value: compile(r"^'((?:\\'|[^'])*)'"),
            double_quoted_value: compile(r#"^"((?:\\"|[^"])*)""#),
            unquoted_value: compile(r"^[^\r\n]*"),
            comment: compile(r"^(?:[^\S\r\n]*#[^\r\n]*)?"),
            end_of_line: compile(r"^[^\S\r\n]*(?:\r\n|\n|\r|$)"),
            rest_of_line: compile(r"^[^\r\n]*(?:\r\n|\r|\n)?"),
            trailing_comment: compile(r"\s+#.*"),
            variable: compile(r"\$\{([^}:]*)(?::-([^}]*))?\}"),
        }
    })
}

struct Reader<'a> {
    text: &'a str,
    position: usize,
    grammar: &'static Grammar,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        self.text.get(self.position..).unwrap_or_default()
    }

    fn read(&mut self, pattern: &Regex) -> Option<regex::Captures<'a>> {
        let rest = self.rest();
        let captures = pattern.captures(rest)?;
        self.position += captures.get(0).map_or(0, |whole| whole.end());
        Some(captures)
    }

    fn group(&mut self, pattern: &Regex) -> Option<String> {
        self.read(pattern)
            .and_then(|captures| captures.get(1).map(|group| group.as_str().to_owned()))
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
}

fn bindings(contents: &str) -> Vec<(String, Option<String>)> {
    let mut reader = Reader {
        text: contents,
        position: 0,
        grammar: grammar(),
    };
    let mut found = Vec::new();
    while reader.position < contents.len() {
        match binding(&mut reader) {
            Ok(Some(entry)) => found.push(entry),
            Ok(None) => {}
            Err(()) => {
                reader.read(&reader.grammar.rest_of_line);
            }
        }
    }
    found
}

fn binding(reader: &mut Reader<'_>) -> Result<Option<(String, Option<String>)>, ()> {
    let grammar = reader.grammar;
    reader.read(&grammar.multiline_whitespace);
    if reader.position >= reader.text.len() {
        return Ok(None);
    }
    reader.read(&grammar.export);
    let key = match reader.peek() {
        Some('#') => None,
        Some('\'') => Some(reader.group(&grammar.single_quoted_key).ok_or(())?),
        _ => Some(reader.group(&grammar.unquoted_key).ok_or(())?),
    };
    reader.read(&grammar.whitespace);
    let value = if reader.peek() == Some('=') {
        reader.read(&grammar.equal_sign);
        Some(value(reader)?)
    } else {
        None
    };
    reader.read(&grammar.comment);
    reader.read(&grammar.end_of_line).ok_or(())?;
    Ok(key.map(|key| (key, value)))
}

fn value(reader: &mut Reader<'_>) -> Result<String, ()> {
    let grammar = reader.grammar;
    match reader.peek() {
        Some('\'') => reader
            .group(&grammar.single_quoted_value)
            .map(|value| decode_escapes(&value, &['\\', '\''])),
        Some('"') => reader.group(&grammar.double_quoted_value).map(|value| {
            decode_escapes(
                &value,
                &['\\', '\'', '"', 'a', 'b', 'f', 'n', 'r', 't', 'v'],
            )
        }),
        None | Some('\n' | '\r') => Some(String::new()),
        Some(_) => reader.read(&grammar.unquoted_value).map(|captures| {
            let raw = captures.get(0).map_or("", |whole| whole.as_str());
            grammar
                .trailing_comment
                .replace(raw, "")
                .trim_end()
                .to_owned()
        }),
    }
    .ok_or(())
}

fn decode_escapes(value: &str, admitted: &[char]) -> String {
    let mut decoded = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\\' {
            decoded.push(character);
            continue;
        }
        match characters
            .peek()
            .copied()
            .filter(|next| admitted.contains(next))
        {
            Some(escaped) => {
                characters.next();
                decoded.push(match escaped {
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\u{b}',
                    other => other,
                });
            }
            None => decoded.push(character),
        }
    }
    decoded
}

fn interpolate(value: &str, declared: &BTreeMap<String, Option<String>>) -> String {
    grammar()
        .variable
        .replace_all(value, |captures: &regex::Captures<'_>| {
            let name = captures.get(1).map_or("", |name| name.as_str());
            match declared.get(name) {
                Some(known) => known.clone().unwrap_or_default(),
                None => std::env::var(name).ok().unwrap_or_else(|| {
                    captures
                        .get(2)
                        .map_or_else(String::new, |default| default.as_str().to_owned())
                }),
            }
        })
        .into_owned()
}
