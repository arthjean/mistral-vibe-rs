const APPROX_CHARS_PER_TOKEN: usize = 4;

const TRUNCATION_MARKER: &str = "\n\n[... truncated ...]\n\n";

#[must_use]
pub fn approx_token_count(text: &str) -> usize {
    text.chars().count().div_ceil(APPROX_CHARS_PER_TOKEN)
}

#[must_use]
pub fn truncate_middle_to_tokens(text: &str, max_tokens: i64) -> String {
    if max_tokens <= 0 {
        return String::new();
    }
    let max_chars = usize::try_from(max_tokens).unwrap_or(usize::MAX);
    let max_chars = max_chars.saturating_mul(APPROX_CHARS_PER_TOKEN);
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let marker_chars = TRUNCATION_MARKER.chars().count();
    let Some(available) = max_chars
        .checked_sub(marker_chars)
        .filter(|available| *available > 0)
    else {
        return head(text, max_chars);
    };
    let kept = available / 2;
    let mut truncated = head(text, kept);
    truncated.push_str(TRUNCATION_MARKER);
    truncated.push_str(&tail(text, available - kept));
    truncated
}

fn head(text: &str, characters: usize) -> String {
    text.chars().take(characters).collect()
}

fn tail(text: &str, characters: usize) -> String {
    let total = text.chars().count();
    text.chars()
        .skip(total.saturating_sub(characters))
        .collect()
}
