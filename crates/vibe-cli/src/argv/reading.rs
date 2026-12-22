use std::ffi::OsString;

use clap::{Arg, ArgAction, Command};

use crate::argparse::Refusal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arity {
    Zero,
    One,
    Optional,
}

#[derive(Debug)]
struct Declared {
    spellings: Vec<String>,
    canonical: String,
    arity: Arity,
    abbreviable: bool,
}

#[derive(Debug)]
enum Token {
    Value,
    Separator,
    Option {
        declared: usize,
        explicit: Option<String>,
    },
    Cluster,
    Ambiguous(Vec<String>),
    Unknown,
}

#[derive(Debug)]
pub(crate) struct Reading {
    pub(crate) argv: Vec<OsString>,
    pub(crate) refusal: Option<Refusal>,
}

pub(crate) fn read(command: &Command, argv: Vec<OsString>, exact_only: &[&str]) -> Reading {
    let declared = declarations(command, exact_only);
    let mut argv = argv.into_iter();
    let mut rewritten: Vec<OsString> = argv.next().into_iter().collect();
    let tokens: Vec<OsString> = argv.collect();
    let kinds = classify_all(&tokens, &declared);
    let mut positionals: Vec<OsString> = Vec::new();
    let mut refusal = None;
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        index += 1;
        match &kinds[index - 1] {
            Token::Value => positionals.push(token.clone()),
            Token::Separator => {}
            Token::Cluster | Token::Unknown => rewritten.push(token.clone()),
            Token::Ambiguous(matches) => {
                refusal = Some(Refusal::Ambiguous {
                    token: token.to_string_lossy().into_owned(),
                    matches: matches.clone(),
                });
                break;
            }
            Token::Option {
                declared: which,
                explicit,
            } => {
                let option = &declared[*which];
                if let Some(explicit) = explicit {
                    if option.arity == Arity::Zero {
                        refusal = Some(Refusal::IgnoredExplicit {
                            argument: option.spellings.join("/"),
                            value: explicit.clone(),
                        });
                        break;
                    }
                    rewritten.push(OsString::from(format!("{}={explicit}", option.canonical)));
                    continue;
                }
                let takes_next =
                    option.arity != Arity::Zero && matches!(kinds.get(index), Some(Token::Value));
                if !takes_next {
                    rewritten.push(OsString::from(&option.canonical));
                    continue;
                }
                let value = &tokens[index];
                index += 1;
                if value.as_encoded_bytes().first() == Some(&b'-') {
                    let mut joined = OsString::from(format!("{}=", option.canonical));
                    joined.push(value);
                    rewritten.push(joined);
                } else {
                    rewritten.push(OsString::from(&option.canonical));
                    rewritten.push(value.clone());
                }
            }
        }
    }
    if !positionals.is_empty() {
        rewritten.push(OsString::from("--"));
        rewritten.extend(positionals);
    }
    Reading {
        argv: rewritten,
        refusal,
    }
}

fn declarations(command: &Command, exact_only: &[&str]) -> Vec<Declared> {
    command
        .get_arguments()
        .filter(|argument| !argument.is_positional())
        .filter_map(|argument| {
            let mut spellings: Vec<String> = Vec::new();
            if let Some(short) = argument.get_short() {
                spellings.push(format!("-{short}"));
            }
            for short in argument.get_all_short_aliases().unwrap_or_default() {
                spellings.push(format!("-{short}"));
            }
            if let Some(long) = argument.get_long() {
                spellings.push(format!("--{long}"));
            }
            for alias in argument.get_all_aliases().unwrap_or_default() {
                spellings.push(format!("--{alias}"));
            }
            let canonical = argument
                .get_long()
                .map(|long| format!("--{long}"))
                .or_else(|| spellings.first().cloned())?;
            Some(Declared {
                spellings,
                canonical,
                arity: arity(argument),
                abbreviable: !exact_only.contains(&argument.get_id().as_str()),
            })
        })
        .collect()
}

fn arity(argument: &Arg) -> Arity {
    if matches!(
        argument.get_action(),
        ArgAction::SetTrue
            | ArgAction::SetFalse
            | ArgAction::Count
            | ArgAction::Help
            | ArgAction::HelpShort
            | ArgAction::HelpLong
            | ArgAction::Version
    ) {
        return Arity::Zero;
    }
    match argument.get_num_args() {
        Some(range) if range.max_values() == 0 => Arity::Zero,
        Some(range) if range.min_values() == 0 => Arity::Optional,
        _ => Arity::One,
    }
}

fn classify_all(tokens: &[OsString], declared: &[Declared]) -> Vec<Token> {
    let mut kinds = Vec::with_capacity(tokens.len());
    let mut separated = false;
    for token in tokens {
        if separated {
            kinds.push(Token::Value);
        } else if token == "--" {
            separated = true;
            kinds.push(Token::Separator);
        } else {
            kinds.push(classify(token, declared));
        }
    }
    kinds
}

fn classify(token: &OsString, declared: &[Declared]) -> Token {
    let Some(text) = token.to_str() else {
        return if token.as_encoded_bytes().first() == Some(&b'-') {
            Token::Unknown
        } else {
            Token::Value
        };
    };
    if !text.starts_with('-') {
        return Token::Value;
    }
    if let Some(which) = exact(declared, text) {
        return Token::Option {
            declared: which,
            explicit: None,
        };
    }
    if text.chars().count() == 1 {
        return Token::Value;
    }
    let (option, explicit) = match text.split_once('=') {
        Some((option, explicit)) => (option, Some(explicit.to_owned())),
        None => (text, None),
    };
    if explicit.is_some()
        && let Some(which) = exact(declared, option)
    {
        return Token::Option {
            declared: which,
            explicit,
        };
    }
    if text.starts_with("--") {
        let mut matches: Vec<(usize, &str)> = Vec::new();
        for (which, entry) in declared.iter().enumerate() {
            if !entry.abbreviable {
                continue;
            }
            for spelling in &entry.spellings {
                if spelling.starts_with(option) {
                    matches.push((which, spelling));
                }
            }
        }
        match matches.as_slice() {
            [] => {}
            [(which, _)] => {
                return Token::Option {
                    declared: *which,
                    explicit,
                };
            }
            many => {
                return Token::Ambiguous(
                    many.iter()
                        .map(|(_, spelling)| (*spelling).to_owned())
                        .collect(),
                );
            }
        }
    } else {
        let short: String = text.chars().take(2).collect();
        if exact(declared, &short).is_some() {
            return Token::Cluster;
        }
    }
    if looks_like_a_negative_number(text) || text.contains(' ') {
        return Token::Value;
    }
    Token::Unknown
}

fn exact(declared: &[Declared], spelling: &str) -> Option<usize> {
    declared
        .iter()
        .position(|entry| entry.spellings.iter().any(|known| known == spelling))
}

fn looks_like_a_negative_number(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('-') else {
        return false;
    };
    let digits = |part: &str| part.chars().all(|character| character.is_ascii_digit());
    match rest.split_once('.') {
        None => !rest.is_empty() && digits(rest),
        Some((whole, fraction)) => !fraction.is_empty() && digits(whole) && digits(fraction),
    }
}

#[cfg(test)]
mod reading_tests;
