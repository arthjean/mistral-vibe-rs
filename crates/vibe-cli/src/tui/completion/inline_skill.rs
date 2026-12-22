use vibe_core::pycompat;

const MIN_SKILL_TOKEN_LEN: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InlineSkillGhost {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) alias: String,
    token_length: usize,
}

impl InlineSkillGhost {
    pub(crate) fn suffix(&self) -> String {
        self.alias.chars().skip(self.token_length).collect()
    }
}

pub(crate) fn token_span(text: &str, cursor: usize, default_mode: bool) -> Option<(usize, usize)> {
    if cursor == 0 || cursor > text.len() || !text.is_char_boundary(cursor) || !default_mode {
        return None;
    }
    if text[cursor..]
        .chars()
        .next()
        .is_some_and(|following| !pycompat::isspace(following))
    {
        return None;
    }
    let start = text[..cursor]
        .char_indices()
        .rev()
        .find(|(_, character)| pycompat::isspace(*character))
        .map_or(0, |(byte, character)| byte + character.len_utf8());
    if text[..start].chars().rev().all(pycompat::isspace) {
        return None;
    }
    let token = &text[start..cursor];
    let mut characters = token.chars();
    let is_skill_token = token.chars().count() >= MIN_SKILL_TOKEN_LEN
        && characters.next() == Some('/')
        && !characters.any(|character| character == '/')
        && !token.contains('@');
    is_skill_token.then_some((start, cursor))
}

pub(crate) fn best_match<'a>(
    token: &str,
    aliases: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let needle = token.to_lowercase();
    let length = token.chars().count();
    aliases
        .into_iter()
        .filter(|alias| alias.chars().count() > length && alias.to_lowercase().starts_with(&needle))
        .min()
        .map(str::to_owned)
}

pub(crate) fn ghost_for<'a>(
    text: &str,
    cursor: usize,
    default_mode: bool,
    aliases: impl IntoIterator<Item = &'a str>,
) -> Option<InlineSkillGhost> {
    let (start, end) = token_span(text, cursor, default_mode)?;
    let token = &text[start..end];
    let alias = best_match(token, aliases)?;
    Some(InlineSkillGhost {
        start,
        end,
        alias,
        token_length: token.chars().count(),
    })
}

pub(crate) fn still_applies(
    ghost: &InlineSkillGhost,
    text: &str,
    cursor: usize,
    default_mode: bool,
) -> bool {
    token_span(text, cursor, default_mode) == Some((ghost.start, ghost.end))
        && ghost
            .alias
            .to_lowercase()
            .starts_with(&text[ghost.start..ghost.end].to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALIASES: [&str; 3] = ["/implement", "/implement-plan", "/deploy"];

    #[test]
    fn the_ghost_previews_the_rest_of_the_smallest_extending_alias() {
        let ghost = ghost_for("fix /imp", 8, true, ALIASES).expect("a ghost");
        assert_eq!((ghost.start, ghost.end), (4, 8));
        assert_eq!(ghost.suffix(), "lement");
        let deeper = ghost_for("fix /implement", 14, true, ALIASES).expect("a deeper ghost");
        assert_eq!(deeper.suffix(), "-plan");
    }

    #[test]
    fn the_first_word_and_other_modes_get_no_ghost() {
        assert_eq!(ghost_for("/imp", 4, true, ALIASES), None);
        assert_eq!(ghost_for("  /imp", 6, true, ALIASES), None);
        assert_eq!(ghost_for("fix /imp", 8, false, ALIASES), None);
    }
}
