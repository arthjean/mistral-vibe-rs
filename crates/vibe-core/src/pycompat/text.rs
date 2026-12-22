use std::sync::LazyLock;

use regex::Regex;

#[must_use]
pub fn isspace(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

#[must_use]
pub fn strip(text: &str) -> &str {
    text.trim_matches(isspace)
}

#[must_use]
pub fn clip(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", text[..end].trim_end_matches(isspace)),
        None => text.to_owned(),
    }
}

#[must_use]
pub const fn is_line_boundary(character: char) -> bool {
    matches!(
        character,
        '\n' | '\r'
            | '\u{b}'
            | '\u{c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

#[must_use]
pub fn splitlines(text: &str, keepends: bool) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if !is_line_boundary(character) {
            continue;
        }
        let mut end = index + character.len_utf8();
        if character == '\r' && characters.peek().is_some_and(|(_, next)| *next == '\n') {
            characters.next();
            end += '\n'.len_utf8();
        }
        lines.push(&text[start..if keepends { end } else { index }]);
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

#[expect(
    clippy::expect_used,
    reason = "the pattern is a compile-time constant that compiles"
)]
static NON_PRINTABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}]").expect("the non-printable pattern compiles"));

#[must_use]
pub fn isprintable(character: char) -> bool {
    if character.is_ascii() {
        return matches!(character, ' '..='~');
    }
    !NON_PRINTABLE.is_match(character.encode_utf8(&mut [0; 4]))
}

#[must_use]
pub fn title(text: &str) -> String {
    let mut titled = String::with_capacity(text.len());
    let mut previous_cased = false;
    for character in text.chars() {
        let cased = character.is_uppercase() || character.is_lowercase();
        if cased && previous_cased {
            titled.extend(character.to_lowercase());
        } else if cased {
            titled.extend(character.to_uppercase());
        } else {
            titled.push(character);
        }
        previous_cased = cased;
    }
    titled
}
