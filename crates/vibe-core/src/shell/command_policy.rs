use super::FIND_EXECUTION_PREDICATES;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CommandPolicy {
    pub(crate) requires_approval: bool,
    pub(crate) inspect_positional_paths: bool,
    pub(crate) inspect_git_repository: bool,
    pub(crate) option_path_values: Vec<String>,
}

impl CommandPolicy {
    fn asking(requires_approval: bool) -> Self {
        Self {
            requires_approval,
            ..Self::default()
        }
    }

    fn reading(option_path_values: Vec<String>) -> Self {
        Self {
            option_path_values,
            ..Self::default()
        }
    }
}

const OPTION_GATED_COMMANDS: [&str; 15] = [
    "date",
    "du",
    "file",
    "find",
    "git",
    "less",
    "md5sum",
    "more",
    "sha1sum",
    "sha256sum",
    "shasum",
    "sort",
    "tree",
    "uniq",
    "wc",
];

const WINDOWS_EXECUTABLE_SUFFIXES: [&str; 4] = [".exe", ".cmd", ".bat", ".com"];

pub(crate) fn command_name(token: &str) -> String {
    let unquoted = token.trim_matches(['"', '\'']).replace('\\', "/");
    let base = unquoted
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    WINDOWS_EXECUTABLE_SUFFIXES
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .map_or_else(|| base.clone(), ToOwned::to_owned)
}

pub(crate) fn has_option_guardrails<S: AsRef<str>>(tokens: &[S]) -> bool {
    tokens
        .first()
        .is_some_and(|first| OPTION_GATED_COMMANDS.contains(&command_name(first.as_ref()).as_str()))
}

pub(crate) fn analyze_command_policy(tokens: &[String]) -> CommandPolicy {
    let Some(first) = tokens.first() else {
        return CommandPolicy::default();
    };
    let args = &tokens[1..];
    match command_name(first).as_str() {
        "date" => date_policy(args),
        "diff" => diff_policy(args),
        "du" => du_policy(args),
        "file" => file_policy(args),
        "find" => find_policy(args),
        "git" => git_policy(args),
        "grep" => grep_policy(args),
        "less" | "more" => less_policy(args),
        "md5sum" | "sha1sum" | "sha256sum" | "shasum" => checksum_policy(args),
        "sort" => sort_policy(args),
        "tree" => tree_policy(args),
        "uniq" => uniq_policy(args),
        "wc" => files0_from_policy(args),
        _ => CommandPolicy::default(),
    }
}

pub(crate) fn path_candidates(tokens: &[String], inspect_positional_paths: bool) -> Vec<String> {
    let Some(first) = tokens.first() else {
        return Vec::new();
    };
    let policy = analyze_command_policy(tokens);
    let mut candidates = policy.option_path_values;
    if !(inspect_positional_paths || policy.inspect_positional_paths) {
        return candidates;
    }
    let program = command_name(first);
    let mut options_ended = false;
    for token in &tokens[1..] {
        if token == "--" {
            options_ended = true;
            continue;
        }
        if !options_ended && token.starts_with('-') {
            continue;
        }
        if program == "chmod" && token.starts_with('+') {
            continue;
        }
        candidates.push(token.clone());
    }
    candidates
}

fn matches_long_option(token: &str, option: &str) -> bool {
    let name = token.split_once('=').map_or(token, |(name, _)| name);
    name == option || (name.starts_with("--") && name != "--" && option.starts_with(name))
}

fn matches_any_long(token: &str, options: &[&str]) -> bool {
    options
        .iter()
        .any(|option| matches_long_option(token, option))
}

fn contains_short_option(token: &str, options: &[char], value_options: &[char]) -> bool {
    if !token.starts_with('-') || token.starts_with("--") {
        return false;
    }
    for option in token.chars().skip(1) {
        if options.contains(&option) {
            return true;
        }
        if value_options.contains(&option) {
            return false;
        }
    }
    false
}

fn option_tokens(args: &[String]) -> &[String] {
    args.iter()
        .position(|token| token == "--")
        .map_or(args, |end| &args[..end])
}

fn long_option_values(args: &[String], options: &[&str]) -> Vec<String> {
    let tokens = option_tokens(args);
    let mut values = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if !matches_any_long(token, options) {
            continue;
        }
        match token.split_once('=') {
            Some((_, attached)) if !attached.is_empty() => values.push(attached.to_owned()),
            Some(_) => {}
            None => {
                if let Some(next) = tokens.get(index + 1) {
                    values.push(next.clone());
                }
            }
        }
    }
    values
}

fn short_option_values(args: &[String], options: &[char], value_options: &[char]) -> Vec<String> {
    let tokens = option_tokens(args);
    let mut values = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if !token.starts_with('-') || token.starts_with("--") {
            continue;
        }
        let cluster = token.chars().collect::<Vec<_>>();
        for (position, option) in cluster.iter().enumerate().skip(1) {
            if options.contains(option) {
                let attached = cluster[position + 1..].iter().collect::<String>();
                if !attached.is_empty() {
                    values.push(attached);
                } else if let Some(next) = tokens.get(index + 1) {
                    values.push(next.clone());
                }
                break;
            }
            if value_options.contains(option) {
                break;
            }
        }
    }
    values
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|character| character.is_ascii_digit())
}

fn sort_policy(args: &[String]) -> CommandPolicy {
    let writes = [
        "--compress-program",
        "--files0-from",
        "--output",
        "--temporary-directory",
    ];
    CommandPolicy {
        requires_approval: option_tokens(args).iter().any(|token| {
            matches_any_long(token, &writes)
                || contains_short_option(token, &['o', 'T'], &['k', 'S', 't'])
        }),
        option_path_values: long_option_values(args, &["--random-source"]),
        ..CommandPolicy::default()
    }
}

fn grep_policy(args: &[String]) -> CommandPolicy {
    let mut values = long_option_values(args, &["--exclude-from", "--file"]);
    values.extend(short_option_values(
        args,
        &['f'],
        &['A', 'B', 'C', 'D', 'd', 'e', 'm'],
    ));
    CommandPolicy::reading(values)
}

fn file_policy(args: &[String]) -> CommandPolicy {
    let mut values = long_option_values(args, &["--files-from"]);
    values.extend(short_option_values(args, &['f'], &['e', 'F', 'P']));
    let mut magic = long_option_values(args, &["--magic-file"]);
    magic.extend(short_option_values(args, &['m'], &['e', 'F', 'P']));
    values.extend(
        magic
            .iter()
            .flat_map(|value| value.split(':').map(ToOwned::to_owned)),
    );
    let gated = [
        "--compile",
        "--files-from",
        "--uncompress",
        "--uncompress-noreport",
    ];
    CommandPolicy {
        requires_approval: option_tokens(args).iter().any(|token| {
            matches_any_long(token, &gated)
                || contains_short_option(token, &['C', 'f', 'z', 'Z'], &['e', 'F', 'm', 'P'])
        }),
        option_path_values: values,
        ..CommandPolicy::default()
    }
}

fn names_files0_from(args: &[String]) -> bool {
    option_tokens(args)
        .iter()
        .any(|token| matches_long_option(token, "--files0-from"))
}

fn files0_from_policy(args: &[String]) -> CommandPolicy {
    CommandPolicy {
        requires_approval: names_files0_from(args),
        option_path_values: long_option_values(args, &["--files0-from"]),
        ..CommandPolicy::default()
    }
}

fn du_policy(args: &[String]) -> CommandPolicy {
    let mut values = long_option_values(args, &["--files0-from"]);
    values.extend(long_option_values(args, &["--exclude-from"]));
    values.extend(short_option_values(args, &['X'], &['B', 'd', 't']));
    CommandPolicy {
        requires_approval: names_files0_from(args),
        option_path_values: values,
        ..CommandPolicy::default()
    }
}

fn date_short_option_state(token: &str) -> (bool, bool, bool) {
    let cluster = token.chars().collect::<Vec<_>>();
    let mut no_set = false;
    let mut input_format = false;
    for (position, option) in cluster.iter().enumerate().skip(1) {
        no_set = no_set || *option == 'j';
        input_format = input_format || *option == 'f';
        if *option == 'I' {
            break;
        }
        if ['d', 'f', 'r', 'v', 'z'].contains(option) {
            return (no_set, input_format, position + 1 == cluster.len());
        }
    }
    (no_set, input_format, false)
}

fn matches_bsd_date_setting_operand(value: &str) -> bool {
    let (date, seconds) = match value.split_once('.') {
        Some((date, seconds)) => (date, Some(seconds)),
        None => (value, None),
    };
    is_digits(date)
        && [2, 4, 6, 8, 10, 12].contains(&date.chars().count())
        && seconds.is_none_or(|seconds| seconds.chars().count() == 2 && is_digits(seconds))
}

fn date_has_setting_operand(args: &[String]) -> bool {
    let mut no_set = false;
    let mut input_format = false;
    let mut positional = Vec::new();
    let mut skip_next = false;
    let mut options_ended = false;
    for token in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if options_ended {
            if !token.starts_with('+') {
                positional.push(token.as_str());
            }
            continue;
        }
        if token == "--" {
            options_ended = true;
            continue;
        }
        if token.starts_with('+') {
            continue;
        }
        if token.starts_with("--") {
            if !token.contains('=')
                && ["--date", "--file", "--reference", "--rfc-3339"].contains(&token.as_str())
            {
                skip_next = true;
            }
            continue;
        }
        if token.starts_with('-') && token != "-" {
            let (token_no_set, token_input_format, takes_next) = date_short_option_state(token);
            no_set = no_set || token_no_set;
            input_format = input_format || token_input_format;
            skip_next = takes_next;
            continue;
        }
        positional.push(token.as_str());
    }
    if no_set || positional.is_empty() {
        return false;
    }
    input_format
        || positional
            .iter()
            .any(|value| matches_bsd_date_setting_operand(value))
}

fn date_policy(args: &[String]) -> CommandPolicy {
    let requires_approval = date_has_setting_operand(args)
        || option_tokens(args).iter().any(|token| {
            matches_long_option(token, "--set")
                || contains_short_option(token, &['s'], &['d', 'f', 'I', 'r'])
        });
    let mut values = long_option_values(args, &["--file"]);
    values.extend(short_option_values(args, &['f'], &['d', 's']));
    CommandPolicy {
        requires_approval,
        option_path_values: values,
        ..CommandPolicy::default()
    }
}

fn diff_policy(args: &[String]) -> CommandPolicy {
    let mut values = long_option_values(args, &["--exclude-from", "--from-file", "--to-file"]);
    values.extend(short_option_values(
        args,
        &['X'],
        &['C', 'D', 'F', 'I', 'L', 'S', 'U', 'W', 'x'],
    ));
    CommandPolicy::reading(values)
}

fn find_policy(args: &[String]) -> CommandPolicy {
    CommandPolicy::asking(
        option_tokens(args)
            .iter()
            .any(|token| FIND_EXECUTION_PREDICATES.contains(&token.as_str())),
    )
}

fn checksum_policy(args: &[String]) -> CommandPolicy {
    CommandPolicy::asking(option_tokens(args).iter().any(|token| {
        matches_long_option(token, "--check") || contains_short_option(token, &['c'], &['a'])
    }))
}

fn tree_policy(args: &[String]) -> CommandPolicy {
    let requires_approval = option_tokens(args).iter().any(|token| {
        matches_long_option(token, "--output")
            || (token.starts_with('-') && !token.starts_with("--") && token[1..].contains('o'))
    });
    CommandPolicy {
        requires_approval,
        inspect_positional_paths: true,
        option_path_values: long_option_values(args, &["--gitfile"]),
        ..CommandPolicy::default()
    }
}

fn git_policy(args: &[String]) -> CommandPolicy {
    let Some(subcommand) = args
        .first()
        .filter(|first| ["diff", "log", "status"].contains(&first.as_str()))
    else {
        return CommandPolicy::default();
    };
    let subcommand_args = &args[1..];
    let options = option_tokens(subcommand_args);
    let risky = [
        "--ext-diff",
        "--help",
        "--output",
        "--remerge-diff",
        "--show-signature",
        "--textconv",
    ];
    let remerges = long_option_values(subcommand_args, &["--diff-merges"])
        .iter()
        .any(|value| matches!(value.to_lowercase().as_str(), "r" | "remerge"));
    let requires_approval = options.iter().any(|token| matches_any_long(token, &risky)) || remerges;
    let mut option_paths = long_option_values(subcommand_args, &["--pathspec-from-file"]);
    if subcommand != "status" {
        option_paths.extend(short_option_values(subcommand_args, &['O'], &[]));
    }
    CommandPolicy {
        requires_approval,
        inspect_positional_paths: subcommand == "diff"
            && options.iter().any(|token| token == "--no-index"),
        inspect_git_repository: true,
        option_path_values: option_paths,
    }
}

fn uniq_policy(args: &[String]) -> CommandPolicy {
    let mut positional = 0_usize;
    let mut skip_next = false;
    let mut options_ended = false;
    for token in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if options_ended {
            positional += 1;
            continue;
        }
        if token == "--" {
            options_ended = true;
            continue;
        }
        if token.starts_with("--") {
            if !token.contains('=')
                && ["--check-chars", "--skip-chars", "--skip-fields"].contains(&token.as_str())
            {
                skip_next = true;
            }
            continue;
        }
        let legacy_plus = token.strip_prefix('+').is_some_and(is_digits);
        if (token.starts_with('-') && token != "-") || legacy_plus {
            let cluster = token.chars().collect::<Vec<_>>();
            for (position, option) in cluster.iter().enumerate().skip(1) {
                if ['f', 's', 'w'].contains(option) {
                    if position + 1 == cluster.len() {
                        skip_next = true;
                    }
                    break;
                }
            }
            continue;
        }
        positional += 1;
    }
    CommandPolicy::asking(positional >= 2)
}

const LESS_LONG_VALUE_OPTIONS: [&str; 23] = [
    "--autosave",
    "--buffers",
    "--cmd",
    "--color",
    "--emouse",
    "--end-prompt",
    "--jump-target",
    "--lesskey-content",
    "--lesskey-context",
    "--lesskey-file",
    "--lesskey-src",
    "--log-file",
    "--max-back-scroll",
    "--max-forw-scroll",
    "--pattern",
    "--prompt",
    "--quotes",
    "--rscroll",
    "--shift",
    "--tabs",
    "--tag",
    "--tag-file",
    "--window",
];

const LESS_APPROVAL_LONG_OPTIONS: [&str; 9] = [
    "--autosave",
    "--cmd",
    "--lesskey-content",
    "--lesskey-context",
    "--lesskey-file",
    "--lesskey-src",
    "--log-file",
    "--tag",
    "--tag-file",
];

const LESS_LONG_NUMERIC_VALUE_OPTIONS: [&str; 13] = [
    "--buffers",
    "--header",
    "--jump-target",
    "--line-num-width",
    "--match-shift",
    "--max-back-scroll",
    "--max-forw-scroll",
    "--modelines",
    "--shift",
    "--status-col-width",
    "--tabs",
    "--wheel-lines",
    "--window",
];

const LESS_SHORT_VALUE_OPTIONS: &str = "\"#DbhjkopPtTxyz";
const LESS_SHORT_NUMERIC_VALUE_OPTIONS: &str = "#bhjxyz";
const LESS_APPROVAL_SHORT_OPTIONS: &str = "koOtT";

fn is_less_long_string_value_option(option: &str) -> bool {
    LESS_LONG_VALUE_OPTIONS
        .iter()
        .chain(&["--intr", "--search-options"])
        .any(|candidate| matches_long_option(option, candidate))
}

fn resumed_requires_approval(suffix: &str) -> bool {
    let suffix = if suffix.starts_with(['-', '+']) {
        suffix.to_owned()
    } else {
        format!("-{suffix}")
    };
    less_policy(&[suffix]).requires_approval
}

fn normalize_less_long_option(token: &str) -> String {
    let token = match token.strip_prefix("--+") {
        Some(rest) => format!("--{rest}"),
        None => token.to_owned(),
    };
    match token.split_once('=') {
        Some((option, value)) => format!("{}={value}", option.to_lowercase()),
        None => token.to_lowercase(),
    }
}

fn less_startup_requires_approval(token: &str) -> bool {
    let command = token
        .strip_prefix("++")
        .unwrap_or_else(|| token.get(1..).unwrap_or_default());
    if command == "g"
        || command == "G"
        || (!command.is_empty() && command.chars().all(|character| character.is_ascii_digit()))
    {
        return false;
    }
    if !(command.starts_with(['/', '?']) && command.chars().all(crate::pycompat::isprintable)) {
        return true;
    }
    less_string_value_requires_approval(&command[1..])
}

fn less_numeric_value_requires_approval(value: &str) -> bool {
    let characters = value.chars().collect::<Vec<_>>();
    let mut index = 0;
    if characters.len() > 1
        && characters[0] == '-'
        && (characters[1].is_ascii_digit() || characters[1] == '.')
    {
        index = 1;
    }
    while index < characters.len()
        && (characters[index].is_ascii_digit() || matches!(characters[index], '.' | ','))
    {
        index += 1;
    }
    let suffix = characters[index..].iter().collect::<String>();
    !suffix.is_empty() && resumed_requires_approval(&suffix)
}

fn less_string_value_requires_approval(value: &str) -> bool {
    match value.split_once('$') {
        Some((_, suffix)) if !suffix.is_empty() => resumed_requires_approval(suffix),
        _ => false,
    }
}

fn less_long_option_requires_approval(token: &str) -> bool {
    if matches_any_long(token, &LESS_APPROVAL_LONG_OPTIONS) {
        return true;
    }
    let Some((option, attached)) = token.split_once('=') else {
        return false;
    };
    if matches_any_long(option, &LESS_LONG_NUMERIC_VALUE_OPTIONS) {
        return less_numeric_value_requires_approval(attached);
    }
    if is_less_long_string_value_option(option) {
        return less_string_value_requires_approval(attached);
    }
    attached.contains('$') && less_string_value_requires_approval(attached)
}

fn less_short_option_action(token: &str) -> (bool, bool) {
    let characters = token.chars().collect::<Vec<_>>();
    let mut index = 1;
    while index < characters.len() {
        let remainder = characters[index..].iter().collect::<String>();
        if remainder.starts_with("--") {
            return (
                less_long_option_requires_approval(&normalize_less_long_option(&remainder)),
                false,
            );
        }
        let option = characters[index];
        if option == '$' {
            index += 1;
            continue;
        }
        if option == '+' {
            return (less_startup_requires_approval(&remainder), false);
        }
        if option.is_ascii_digit() {
            return (less_numeric_value_requires_approval(&remainder), false);
        }
        if LESS_APPROVAL_SHORT_OPTIONS.contains(option) {
            return (true, false);
        }
        if !LESS_SHORT_VALUE_OPTIONS.contains(option) {
            index += 1;
            continue;
        }
        let attached = characters[index + 1..].iter().collect::<String>();
        let requires_approval = !attached.is_empty()
            && if LESS_SHORT_NUMERIC_VALUE_OPTIONS.contains(option) {
                less_numeric_value_requires_approval(&attached)
            } else {
                less_string_value_requires_approval(&attached)
            };
        return (requires_approval, attached.is_empty());
    }
    (false, false)
}

fn less_policy(args: &[String]) -> CommandPolicy {
    if args
        .iter()
        .any(|argument| !argument.chars().all(crate::pycompat::isprintable))
    {
        return CommandPolicy::asking(true);
    }
    for argument in args {
        let Some((_, resumed)) = argument.split_once('$') else {
            continue;
        };
        let resumed = resumed.trim_start();
        if !resumed.is_empty() && resumed_requires_approval(resumed) {
            return CommandPolicy::asking(true);
        }
    }
    let mut skip_next = false;
    for argument in args {
        let ends_options = argument == "--";
        for token in argument.split_whitespace() {
            if skip_next {
                skip_next = false;
                continue;
            }
            if token == "--" && ends_options {
                return CommandPolicy::default();
            }
            if token.starts_with('+') && less_startup_requires_approval(token) {
                return CommandPolicy::asking(true);
            }
            if token.starts_with("--") {
                let normalized = normalize_less_long_option(token);
                if less_long_option_requires_approval(&normalized) {
                    return CommandPolicy::asking(true);
                }
                if !normalized.contains('=')
                    && LESS_LONG_VALUE_OPTIONS.contains(&normalized.as_str())
                {
                    skip_next = true;
                }
                continue;
            }
            if !token.starts_with('-') {
                continue;
            }
            let (requires_approval, takes_next) = less_short_option_action(token);
            if requires_approval {
                return CommandPolicy::asking(true);
            }
            skip_next = takes_next;
        }
    }
    CommandPolicy::default()
}

#[cfg(test)]
mod command_policy_tests;
