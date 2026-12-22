use regex::Regex;

#[derive(Debug, Clone)]
enum NamePattern {
    Glob(Vec<char>),
    Regex(Regex),
}

#[derive(Debug, Clone, Default)]
pub struct NameFilter {
    patterns: Vec<NamePattern>,
    invalid: Vec<String>,
}

impl NameFilter {
    #[must_use]
    pub fn new<S: AsRef<str>>(entries: &[S]) -> Self {
        let mut patterns = Vec::new();
        let mut invalid = Vec::new();
        for entry in entries {
            let entry = entry.as_ref().trim();
            if entry.is_empty() {
                continue;
            }
            if let Some(expression) = entry.strip_prefix("re:") {
                match Regex::new(&format!("(?i)^(?:{expression})$")) {
                    Ok(compiled) => patterns.push(NamePattern::Regex(compiled)),
                    Err(_) => invalid.push(entry.to_owned()),
                }
            } else {
                patterns.push(NamePattern::Glob(entry.to_lowercase().chars().collect()));
            }
        }
        Self { patterns, invalid }
    }

    #[must_use]
    pub fn invalid(&self) -> &[String] {
        &self.invalid
    }

    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        let lowered = name.to_lowercase().chars().collect::<Vec<_>>();
        self.patterns.iter().any(|pattern| match pattern {
            NamePattern::Glob(glob) => matches_glob(glob, &lowered),
            NamePattern::Regex(expression) => expression.is_match(name),
        })
    }
}

#[must_use]
pub fn pattern_matches(pattern: &str, value: &str) -> bool {
    matches_glob(
        &pattern.chars().collect::<Vec<_>>(),
        &value.chars().collect::<Vec<_>>(),
    )
}

#[must_use]
pub fn fnmatch(pattern: &str, value: &str) -> bool {
    if cfg!(windows) {
        let normcase = |text: &str| text.replace('/', "\\").to_lowercase();
        return pattern_matches(&normcase(pattern), &normcase(value));
    }
    pattern_matches(pattern, value)
}

fn matches_glob(pattern: &[char], value: &[char]) -> bool {
    let (mut pattern_index, mut value_index) = (0_usize, 0_usize);
    let mut star: Option<(usize, usize)> = None;
    loop {
        let candidate = value.get(value_index).copied();
        let matched = match pattern.get(pattern_index) {
            Some('*') => {
                star = Some((pattern_index, value_index));
                pattern_index = pattern_index.saturating_add(1);
                continue;
            }
            Some('?') => candidate.is_some(),
            Some('[') => match class_end(pattern, pattern_index) {
                Some(end) => {
                    let matched = candidate.is_some_and(|candidate| {
                        class_matches(
                            pattern
                                .get(pattern_index.saturating_add(1)..end)
                                .unwrap_or_default(),
                            candidate,
                        )
                    });
                    if matched {
                        pattern_index = end;
                    }
                    matched
                }
                None => candidate == Some('['),
            },
            Some(literal) => candidate == Some(*literal),
            None if value_index == value.len() => return true,
            None => false,
        };
        if matched {
            pattern_index = pattern_index.saturating_add(1);
            value_index = value_index.saturating_add(1);
            continue;
        }
        let Some((star_index, consumed)) = star else {
            return false;
        };
        if consumed >= value.len() {
            return false;
        }
        pattern_index = star_index.saturating_add(1);
        value_index = consumed.saturating_add(1);
        star = Some((star_index, value_index));
    }
}

fn class_end(pattern: &[char], start: usize) -> Option<usize> {
    let mut index = start.saturating_add(1);
    if pattern.get(index) == Some(&'!') {
        index = index.saturating_add(1);
    }
    if pattern.get(index) == Some(&']') {
        index = index.saturating_add(1);
    }
    while let Some(character) = pattern.get(index) {
        if *character == ']' {
            return Some(index);
        }
        index = index.saturating_add(1);
    }
    None
}

fn class_matches(body: &[char], candidate: char) -> bool {
    let (negated, body) = match body.split_first() {
        Some(('!', rest)) => (true, rest),
        _ => (false, body),
    };
    let mut index = 0_usize;
    let mut found = false;
    while let Some(member) = body.get(index) {
        let range_end = if body.get(index.saturating_add(1)) == Some(&'-') {
            body.get(index.saturating_add(2)).copied()
        } else {
            None
        };
        if let Some(range_end) = range_end {
            if (*member..=range_end).contains(&candidate) {
                found = true;
            }
            index = index.saturating_add(3);
        } else {
            if *member == candidate {
                found = true;
            }
            index = index.saturating_add(1);
        }
    }
    found != negated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(entries: &[&str]) -> NameFilter {
        NameFilter::new(entries)
    }

    #[test]
    fn a_glob_entry_matches_every_name_it_covers() {
        let serena = filter(&["serena_*"]);
        assert!(serena.matches("serena_find"));
        assert!(serena.matches("serena_replace_symbol_body"));
        assert!(!serena.matches("read_file"));
        assert!(!serena.matches("mcp_serena_find"));
    }

    #[test]
    fn a_glob_entry_carries_the_single_character_and_class_forms() {
        assert!(filter(&["bash_?"]).matches("bash_1"));
        assert!(!filter(&["bash_?"]).matches("bash_12"));
        assert!(filter(&["[rw]ead*"]).matches("read_file"));
        assert!(!filter(&["[!rw]ead*"]).matches("read_file"));
        assert!(filter(&["read_file[0-9]"]).matches("read_file7"));
        assert!(!filter(&["[a-]b"]).matches("a-b"));
        assert!(filter(&["[]]"]).matches("]"));
        assert!(!filter(&["[]]"]).matches("x"));
        assert!(filter(&["read[file"]).matches("read[file"));
    }

    #[test]
    fn an_entry_prefixed_with_re_is_a_full_match_regular_expression() {
        let expression = filter(&["re:serena.*"]);
        assert!(expression.matches("serena_find"));
        assert!(!expression.matches("mcp_serena_find"));
        assert!(!filter(&["re:read"]).matches("read_file"));
        assert!(filter(&["re:read_(file|many)"]).matches("read_many"));
    }

    #[test]
    fn matching_ignores_case_in_both_forms() {
        assert!(filter(&["SERENA_*"]).matches("serena_find"));
        assert!(filter(&["serena_find"]).matches("Serena_Find"));
        assert!(filter(&["re:SERENA_.*"]).matches("serena_find"));
    }

    #[test]
    fn blank_entries_are_skipped_and_leave_the_list_matching_nothing() {
        let blank = filter(&["", "   "]);
        assert!(!blank.matches("read_file"));
        assert!(blank.invalid().is_empty());
        assert!(filter(&["  serena_*  "]).matches("serena_find"));
    }

    #[test]
    fn an_expression_that_does_not_compile_is_reported_and_matches_nothing() {
        let broken = filter(&["re:[", "read_file"]);
        assert_eq!(broken.invalid(), ["re:[".to_owned()]);
        assert!(broken.matches("read_file"));
        assert!(!broken.matches("["));
    }

    #[test]
    fn a_star_matches_across_any_run_including_none() {
        assert!(filter(&["*"]).matches("anything"));
        assert!(filter(&["a*b"]).matches("ab"));
        assert!(filter(&["a*b"]).matches("azzb"));
        assert!(!filter(&["a*b"]).matches("zab"));
        assert!(filter(&["*_file"]).matches("read_file"));
        assert!(filter(&["*a*b*"]).matches("xaybz"));
    }
}
