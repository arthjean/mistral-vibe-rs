use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::commands::{COMMANDS, CommandContext, CommandDefinition, command_available_in};
use super::shortcuts::Chord;

pub(super) struct KeyStroke {
    code: KeyCode,
    modifiers: KeyModifiers,
    name: &'static str,
}

impl KeyStroke {
    const fn new(code: KeyCode, modifiers: KeyModifiers, name: &'static str) -> Self {
        Self {
            code,
            modifiers,
            name,
        }
    }

    fn binds(&self, key: KeyEvent) -> bool {
        const SIGNIFICANT: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::SHIFT);
        self.code == key.code && self.modifiers == key.modifiers.intersection(SIGNIFICANT)
    }

    #[cfg(test)]
    pub(super) fn event(&self) -> KeyEvent {
        KeyEvent::new(self.code, self.modifiers)
    }
}

pub(super) struct Shortcut {
    pub keys: &'static [KeyStroke],
    pub chord: Chord,
    text: &'static str,
}

impl Shortcut {
    pub(super) fn line(&self) -> String {
        let mut names: Vec<&str> = Vec::new();
        for stroke in self.keys {
            if !names.contains(&stroke.name) {
                names.push(stroke.name);
            }
        }
        let spans = names
            .into_iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(" / ");
        format!("- {spans} {}", self.text)
    }

    fn binds(&self, key: KeyEvent) -> bool {
        self.keys.iter().any(|stroke| stroke.binds(key))
    }
}

const CONTROL: KeyModifiers = KeyModifiers::CONTROL;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const NONE: KeyModifiers = KeyModifiers::NONE;

pub(super) const SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        keys: &[KeyStroke::new(KeyCode::Enter, NONE, "Enter")],
        chord: Chord::Submit,
        text: "Send the prompt",
    },
    Shortcut {
        keys: &[
            KeyStroke::new(KeyCode::Char('j'), CONTROL, "Ctrl+J"),
            KeyStroke::new(KeyCode::Enter, SHIFT, "Shift+Enter"),
        ],
        chord: Chord::Newline,
        text: "Start a new line",
    },
    Shortcut {
        keys: &[KeyStroke::new(KeyCode::Esc, NONE, "Escape")],
        chord: Chord::Escape,
        text: "Stop the agent or dismiss an overlay",
    },
    Shortcut {
        keys: &[
            KeyStroke::new(KeyCode::Char('c'), CONTROL, "Ctrl+C"),
            KeyStroke::new(KeyCode::Char('d'), CONTROL, "Ctrl+D"),
        ],
        chord: Chord::Quit,
        text: "Quit, or clear a non-empty prompt first",
    },
    Shortcut {
        keys: &[KeyStroke::new(KeyCode::Char('g'), CONTROL, "Ctrl+G")],
        chord: Chord::ExternalEditor,
        text: "Open the prompt in an external editor",
    },
    Shortcut {
        keys: &[KeyStroke::new(KeyCode::Char('o'), CONTROL, "Ctrl+O")],
        chord: Chord::ToggleTools,
        text: "Fold and unfold tool output",
    },
    Shortcut {
        keys: &[
            KeyStroke::new(KeyCode::BackTab, SHIFT, "Shift+Tab"),
            KeyStroke::new(KeyCode::BackTab, NONE, "Shift+Tab"),
            KeyStroke::new(KeyCode::Tab, SHIFT, "Shift+Tab"),
        ],
        chord: Chord::CycleAgent,
        text: "Switch to the next agent",
    },
    Shortcut {
        keys: &[KeyStroke::new(KeyCode::Esc, NONE, "Esc Esc")],
        chord: Chord::Escape,
        text: "Rewind to an earlier message, on an empty prompt",
    },
];

pub(super) fn chord_for(key: KeyEvent) -> Option<Chord> {
    SHORTCUTS
        .iter()
        .find(|shortcut| shortcut.binds(key))
        .map(|shortcut| shortcut.chord)
}

pub(super) const FEATURES: &[&str] = &[
    "- `!<command>` Run a shell command without the agent",
    "- `@path/to/file` Complete a path from the workspace",
];

pub(super) const HEADINGS: [&str; 3] = [
    "### Key Bindings",
    "### Input Prefixes",
    "### Available Commands",
];

pub(super) fn command_line(command: &CommandDefinition, context: &CommandContext) -> String {
    let canonical = format!("/{}", command.name);
    let mut aliases = command.aliases.to_vec();
    aliases.sort_unstable_by(|left, right| {
        (*left != canonical.as_str(), *left).cmp(&(*right != canonical.as_str(), *right))
    });
    let spans = aliases
        .into_iter()
        .map(|alias| format!("`{alias}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("- {spans}: {}", context.description(command))
}

pub(super) fn document(context: &CommandContext) -> String {
    let mut commands = COMMANDS
        .iter()
        .filter(|command| command_available_in(command, context))
        .collect::<Vec<_>>();
    commands.sort_unstable_by_key(|command| command.name);

    let mut lines = vec![HEADINGS[0].to_owned(), String::new()];
    lines.extend(SHORTCUTS.iter().map(Shortcut::line));
    lines.push(String::new());
    lines.push(HEADINGS[1].to_owned());
    lines.push(String::new());
    lines.extend(FEATURES.iter().copied().map(str::to_owned));
    lines.push(String::new());
    lines.push(HEADINGS[2].to_owned());
    lines.push(String::new());
    lines.extend(
        commands
            .into_iter()
            .map(|command| command_line(command, context)),
    );
    lines.join("\n")
}

#[cfg(test)]
#[path = "help_tests.rs"]
mod help_tests;
