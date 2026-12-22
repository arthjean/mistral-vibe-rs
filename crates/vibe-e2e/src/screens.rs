use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::process::Command;
use crate::pty::{Key, Screen, Tui};
use crate::world::World;
use crate::{Failure, scaled};

pub const QUIET: Duration = Duration::from_millis(900);

pub const STEP_DEADLINE: Duration = Duration::from_secs(30);

pub const MASKED: char = '\u{2591}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Type(&'static str),
    Keys(Vec<Key>),
    Submit,
    Resize(u16, u16),
    WaitFor(&'static str),
    WaitGone(&'static str),
    Settle,
    Pause(u64),
    Snapshot(&'static str),
    Exit(&'static str),
}

impl Step {
    #[must_use]
    pub fn describe(&self) -> Value {
        match self {
            Self::Type(text) => json!({"type": text}),
            Self::Keys(keys) => json!({"keys": keys.iter().map(describe_key).collect::<Vec<_>>()}),
            Self::Submit => json!("submit"),
            Self::Resize(cols, rows) => json!({"resize": [cols, rows]}),
            Self::WaitFor(text) => json!({"waitFor": text}),
            Self::WaitGone(text) => json!({"waitGone": text}),
            Self::Settle => json!("settle"),
            Self::Pause(milliseconds) => json!({"pause": milliseconds}),
            Self::Snapshot(name) => json!({"snapshot": name}),
            Self::Exit(name) => json!({"exit": name}),
        }
    }
}

fn describe_key(key: &Key) -> String {
    match key {
        Key::Text(text) => format!("text:{text}"),
        Key::Paste(text) => format!("paste:{text}"),
        Key::Ctrl(letter) => format!("ctrl+{letter}"),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

#[derive(Debug, Clone)]
pub struct Script {
    pub name: &'static str,
    pub size: (u16, u16),
    pub arguments: Vec<&'static str>,
    pub authored: Vec<&'static str>,
    pub steps: Vec<Step>,
}

impl Script {
    #[must_use]
    pub fn describe(&self) -> Value {
        json!({
            "size": [self.size.0, self.size.1],
            "arguments": self.arguments,
            "steps": self.steps.iter().map(Step::describe).collect::<Vec<_>>(),
        })
    }

    fn authored(&self) -> Vec<&'static str> {
        let typed = self.steps.iter().filter_map(|step| match step {
            Step::Type(text) => Some(*text),
            _ => None,
        });
        let mut authored: Vec<&'static str> = typed.chain(self.authored.iter().copied()).collect();
        authored.sort_by_key(|text| std::cmp::Reverse(text.chars().count()));
        authored
    }
}

#[derive(Debug, Clone)]
pub struct Masks {
    pub ranges: Vec<(char, char, &'static str)>,
    pub drawn_cursor: Option<&'static str>,
    pub tokens: Vec<(String, &'static str)>,
}

impl Default for Masks {
    fn default() -> Self {
        Self {
            ranges: vec![(
                '\u{2800}',
                '\u{28ff}',
                "braille cells animate: the startup logo never stops and spinners turn",
            )],
            drawn_cursor: Some(
                "the composer blinks its own cursor by drawing a cell inverted over palette color \
                 0, wherever the hidden terminal cursor is left",
            ),
            tokens: Vec::new(),
        }
    }
}

impl Masks {
    #[must_use]
    pub fn for_world(mut self, world: &World) -> Self {
        let mut add = |path: std::path::PathBuf, token: &'static str| {
            let text = path.to_string_lossy().into_owned();
            self.tokens.push((text.replace('\\', "/"), token));
            self.tokens.push((text.replace('/', "\\"), token));
            self.tokens.push((text, token));
        };
        add(world.work(), "<work>");
        add(world.home(), "<home>");
        add(world.root().to_path_buf(), "<world>");
        self.tokens
            .push((world.platform().base().to_owned(), "<platform>"));
        self.tokens
            .sort_by_key(|(text, _)| std::cmp::Reverse(text.len()));
        self.tokens.dedup();
        self
    }

    #[must_use]
    pub fn describe(&self) -> Value {
        let tokens: BTreeSet<&str> = self.tokens.iter().map(|(_, token)| *token).collect();
        json!({
            "ranges": self.ranges.iter().map(|(from, to, why)| json!({
                "from": format!("U+{:04X}", u32::from(*from)),
                "to": format!("U+{:04X}", u32::from(*to)),
                "reason": why,
            })).collect::<Vec<_>>(),
            "drawnCursor": self.drawn_cursor,
            "tokens": tokens,
        })
    }

    fn masks(&self, character: char) -> bool {
        self.ranges
            .iter()
            .any(|(from, to, _)| (*from..=*to).contains(&character))
    }

    fn tokenize(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for (literal, token) in &self.tokens {
            if !literal.is_empty() {
                text = text.replace(literal.as_str(), token);
            }
        }
        for token in ["<work>", "<home>", "<world>"] {
            let mut rest = text.as_str();
            let mut out = String::new();
            while let Some(index) = rest.find(token) {
                out.push_str(&rest[..index + token.len()]);
                rest = &rest[index + token.len()..];
                let path_end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
                out.push_str(&rest[..path_end].replace('\\', "/"));
                rest = &rest[path_end..];
            }
            out.push_str(rest);
            text = out;
        }
        text
    }
}

fn class(cell: &vt100::Cell) -> Option<String> {
    let kind = |color: vt100::Color| match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(_) => Some("palette"),
        vt100::Color::Rgb(..) => Some("rgb"),
    };
    let mut parts = Vec::new();
    if let Some(kind) = kind(cell.fgcolor()) {
        parts.push(format!("fg:{kind}"));
    }
    if let Some(kind) = kind(cell.bgcolor()) {
        parts.push(format!("bg:{kind}"));
    }
    if cell.bold() {
        parts.push("bold".to_owned());
    }
    if cell.inverse() {
        parts.push("inverse".to_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn masked_row(screen: &Screen, row: u16, masks: &Masks) -> (String, Vec<bool>) {
    let (cols, _) = screen.size();
    let cells: Vec<(String, bool, bool)> = (0..cols)
        .map(|col| match screen.cell(row, col) {
            Some(cell) if cell.is_wide_continuation() => (String::new(), false, true),
            Some(cell) => {
                let contents = cell.contents();
                let masked = contents.chars().any(|c| masks.masks(c));
                let shown = if contents.is_empty() { " " } else { contents };
                (shown.to_owned(), masked, false)
            }
            None => (" ".to_owned(), false, false),
        })
        .collect();
    let spreads = |index: usize| {
        let (contents, masked, continuation) = &cells[index];
        *masked || (!continuation && contents.trim().is_empty())
    };
    let mut masked: Vec<bool> = vec![false; cells.len()];
    for index in (0..cells.len()).filter(|index| cells[*index].1) {
        let mut left = index;
        while left > 0 && spreads(left - 1) {
            left -= 1;
        }
        let mut right = index;
        while right + 1 < cells.len() && spreads(right + 1) {
            right += 1;
        }
        masked[left..=right].fill(true);
    }
    let text: String = cells
        .iter()
        .zip(&masked)
        .filter(|((_, _, continuation), _)| !continuation)
        .map(|((contents, _, _), masked)| {
            if *masked {
                MASKED.to_string()
            } else {
                contents.clone()
            }
        })
        .collect();
    (text.trim_end().to_owned(), masked)
}

fn authored_only(text: &str, authored: &[&str]) -> bool {
    let mut rest = text.to_owned();
    for piece in authored {
        if !piece.is_empty() {
            rest = rest.replace(piece, " ");
        }
    }
    for token in ["<work>", "<home>", "<world>", "<platform>"] {
        rest = rest.replace(token, " ");
    }
    !rest.chars().any(char::is_alphanumeric)
}

fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

#[must_use]
pub fn normalized(
    screen: &Screen,
    titles: &[String],
    authored: &[&str],
    masks: &Masks,
    program: &str,
) -> Value {
    let (cols, rows) = screen.size();
    let mut texts = Vec::new();
    let mut attributes = Vec::new();
    for row in 0..rows {
        let (text, masked) = masked_row(screen, row, masks);
        let text = masks.tokenize(&text);
        texts.push(if authored_only(&text, authored) {
            json!({"text": text})
        } else {
            json!({"prose": text.chars().count(), "sha256": sha256(&text)})
        });
        let mut runs: Vec<(u16, u16, String)> = Vec::new();
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            let drawn_cursor = masks.drawn_cursor.is_some()
                && cell.inverse()
                && cell.bgcolor() == vt100::Color::Idx(0);
            let hidden = drawn_cursor || masked.get(usize::from(col)).copied().unwrap_or(false);
            let class = if hidden { None } else { class(cell) };
            let Some(class) = class else { continue };
            match runs.last_mut() {
                Some((start, length, last)) if *last == class && *start + *length == col => {
                    *length += 1;
                }
                _ => runs.push((col, 1, class)),
            }
        }
        if !runs.is_empty() {
            attributes.push(json!({
                "row": row,
                "runs": runs.into_iter().map(|(col, length, class)| json!([col, length, class])).collect::<Vec<_>>(),
            }));
        }
    }
    let kept: BTreeSet<String> = titles
        .iter()
        .map(|title| masks.tokenize(title))
        .filter(|title| {
            program.is_empty()
                || (*title != program && title.replace('\\', "/") != program.replace('\\', "/"))
        })
        .collect();
    json!({
        "size": [cols, rows],
        "alternate": screen.alternate(),
        "cursor": cursor(screen),
        "rows": texts,
        "attributes": attributes,
        "titles": kept,
    })
}

fn cursor(screen: &Screen) -> Value {
    if screen.cursor_visible() {
        let (row, col) = screen.cursor();
        json!({"row": row, "col": col, "visible": true})
    } else {
        json!({"visible": false})
    }
}

#[derive(Debug, Clone)]
pub struct Stalled {
    pub message: String,
    pub snapshot: usize,
    pub screen: Value,
}

impl From<Stalled> for Failure {
    fn from(stalled: Stalled) -> Self {
        Self(stalled.message)
    }
}

pub fn play(
    world: &World,
    command: Command,
    script: &Script,
    masks: &Masks,
) -> Result<Value, Stalled> {
    let masks = masks.clone().for_world(world);
    let authored = script.authored();
    let program = command.program().to_string_lossy().into_owned();
    let stalled = |message: String, snapshot: usize, screen: Value| Stalled {
        message,
        snapshot,
        screen,
    };
    let mut tui = command
        .args(script.arguments.iter().copied())
        .spawn_tui(script.size.0, script.size.1)
        .map_err(|Failure(message)| stalled(message, 0, Value::Null))?;
    let view = |tui: &Tui| normalized(&tui.screen(), &tui.titles(), &authored, &masks, &program);
    let mut snapshots = Vec::new();
    for step in &script.steps {
        let fail = |tui: &Tui, message: String, snapshots: &Vec<Value>| {
            stalled(
                format!("{}: {message}", script.name),
                snapshots.len(),
                view(tui),
            )
        };
        match step {
            Step::Type(text) => tui
                .type_text(text)
                .map_err(|Failure(m)| fail(&tui, m, &snapshots))?,
            Step::Keys(keys) => tui
                .send(keys)
                .map_err(|Failure(m)| fail(&tui, m, &snapshots))?,
            Step::Submit => {
                settle(&mut tui, &view).map_err(|m| fail(&tui, m, &snapshots))?;
                tui.send(&[Key::Enter])
                    .map_err(|Failure(m)| fail(&tui, m, &snapshots))?;
            }
            Step::Resize(cols, rows) => tui
                .resize(*cols, *rows)
                .map_err(|Failure(m)| fail(&tui, m, &snapshots))?,
            Step::WaitFor(text) => {
                tui.wait_text(text, STEP_DEADLINE)
                    .map_err(|Failure(m)| fail(&tui, m, &snapshots))?;
            }
            Step::WaitGone(text) => {
                tui.wait_screen(
                    &format!("no {text:?}"),
                    |screen| !screen.contains(text),
                    STEP_DEADLINE,
                )
                .map_err(|Failure(m)| fail(&tui, m, &snapshots))?;
            }
            Step::Settle => {
                settle(&mut tui, &view).map_err(|m| fail(&tui, m, &snapshots))?;
            }
            Step::Pause(milliseconds) => std::thread::sleep(Duration::from_millis(*milliseconds)),
            Step::Snapshot(name) => {
                let screen = settle(&mut tui, &view).map_err(|m| fail(&tui, m, &snapshots))?;
                snapshots.push(json!({"name": name, "screen": screen}));
            }
            Step::Exit(name) => {
                let exit = tui
                    .wait_exit(STEP_DEADLINE)
                    .map_err(|Failure(m)| fail(&tui, m, &snapshots))?;
                snapshots.push(json!({"name": name, "exit": exit.code, "screen": view(&tui)}));
            }
        }
    }
    tui.kill();
    Ok(json!({"snapshots": snapshots}))
}

fn settle(tui: &mut Tui, view: &impl Fn(&Tui) -> Value) -> Result<Value, String> {
    let deadline = scaled(STEP_DEADLINE);
    let started = Instant::now();
    let mut last = view(tui);
    let mut since = Instant::now();
    let mut changed = None;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let now = view(tui);
        if now == last {
            if since.elapsed() >= QUIET {
                return Ok(now);
            }
        } else {
            changed = first_difference(&last, &now);
            last = now;
            since = Instant::now();
        }
        if started.elapsed() >= deadline {
            return Err(format!(
                "the masked screen kept changing for {deadline:?}; declare a mask for the cells \
                 that vary (the last change: {})",
                changed.as_deref().unwrap_or("none recorded")
            ));
        }
    }
}

#[must_use]
pub fn first_difference(expected: &Value, actual: &Value) -> Option<String> {
    for key in ["size", "alternate", "cursor", "titles"] {
        if expected.get(key) != actual.get(key) {
            return Some(format!(
                "{key}: expected {}, found {}",
                expected.get(key).unwrap_or(&Value::Null),
                actual.get(key).unwrap_or(&Value::Null)
            ));
        }
    }
    let rows = |screen: &Value| screen["rows"].as_array().cloned().unwrap_or_default();
    let (left, right) = (rows(expected), rows(actual));
    for (index, (a, b)) in left.iter().zip(&right).enumerate() {
        if a == b {
            continue;
        }
        let column = match (a["text"].as_str(), b["text"].as_str()) {
            (Some(a), Some(b)) => a
                .chars()
                .zip(b.chars())
                .position(|(x, y)| x != y)
                .unwrap_or_else(|| a.chars().count().min(b.chars().count()))
                .to_string(),
            _ => "unknown (a digested row)".to_owned(),
        };
        return Some(format!(
            "row {index}, column {column}: expected {a}, found {b}"
        ));
    }
    (left.len() != right.len())
        .then(|| format!("{} rows expected, {} found", left.len(), right.len()))
        .or_else(|| {
            let attributes =
                |screen: &Value| screen["attributes"].as_array().cloned().unwrap_or_default();
            let (left, right) = (attributes(expected), attributes(actual));
            left.iter()
                .zip(&right)
                .find(|(a, b)| a != b)
                .map(|(a, b)| format!("attributes: expected {a}, found {b}"))
                .or_else(|| (expected != actual).then(|| "the attribute rows differ".to_owned()))
        })
}

#[must_use]
pub fn render(screen: &Value) -> String {
    let mut out = String::new();
    for (index, row) in screen["rows"].as_array().into_iter().flatten().enumerate() {
        let line = row["text"].as_str().map_or_else(
            || {
                format!(
                    "<{} characters, {}>",
                    row["prose"],
                    &row["sha256"].as_str().unwrap_or("")
                        [..12.min(row["sha256"].as_str().unwrap_or("").len())]
                )
            },
            str::to_owned,
        );
        let _ = writeln!(out, "{index:02}|{line}");
    }
    out
}

#[cfg(test)]
mod screens_tests;
