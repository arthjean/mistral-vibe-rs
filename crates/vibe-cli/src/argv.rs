use std::ffi::OsString;

use clap::{Arg, CommandFactory, Error, FromArgMatches};
use vibe_core::pycompat;

use crate::Arguments;
use crate::argparse::{self, Refusal, error_block};

pub(crate) mod reading;

const UPDATE_COMMAND: &str = "update";

pub(crate) const PORT_ONLY_ARGUMENTS: &[&str] = &[
    "tool_filters",
    "provider_style",
    "model",
    "input_price",
    "output_price",
    "api_base",
    "credential_environment",
    "session_root",
    "fake_response",
];

pub const SMART_APPROVE_AGENT: &str = "smart-approve";

pub struct ParseFailure {
    pub rendered: String,
    pub exit: u8,
    pub use_stderr: bool,
}

pub fn parse_arguments<I, T>(argv: I) -> Result<Arguments, ParseFailure>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut argv = argv.into_iter().map(Into::into).collect::<Vec<OsString>>();
    if let Some(first) = argv.get_mut(1)
        && first == UPDATE_COMMAND
    {
        *first = OsString::from("--check-upgrade");
    }
    let command = Arguments::command();
    let reading = reading::read(&command, argv, PORT_ONLY_ARGUMENTS);
    let matches = command
        .try_get_matches_from(reading.argv)
        .map_err(|error| failure(&error))?;
    if let Some(refusal) = reading.refusal {
        return Err(refused(&refusal));
    }
    let mut arguments = Arguments::from_arg_matches(&matches).map_err(|error| failure(&error))?;
    if arguments.smart_approve {
        arguments.experimental_harness = true;
        if arguments.agent.is_none() {
            arguments.agent = Some(SMART_APPROVE_AGENT.to_owned());
        }
    }
    Ok(arguments)
}

fn refused(refusal: &Refusal) -> ParseFailure {
    ParseFailure {
        rendered: error_block(&usage(), "vibe", &refusal.to_string()),
        exit: 2,
        use_stderr: true,
    }
}

fn usage() -> String {
    let usage = Arguments::command().render_usage().to_string();
    usage
        .strip_prefix("Usage: ")
        .map_or(usage.clone(), |rest| format!("usage: {rest}"))
}

fn failure(error: &Error) -> ParseFailure {
    ParseFailure {
        rendered: render(error),
        exit: error.exit_code().clamp(0, i32::from(u8::MAX)) as u8,
        use_stderr: error.use_stderr(),
    }
}

fn render(error: &Error) -> String {
    let Some(refusal) = argparse::refusal(error, &Arguments::command(), argparse_type) else {
        return error.render().to_string();
    };
    error_block(&usage(), "vibe", &refusal.to_string())
}

fn argparse_type(argument: &Arg) -> Option<&'static str> {
    match argument.get_id().as_str() {
        "max_turns" | "max_tokens" => Some("int"),
        "max_price" | "input_price" | "output_price" => Some("float"),
        _ => None,
    }
}

pub fn python_int(value: &str) -> Result<i64, String> {
    let parsed =
        pycompat::parse_int(value).ok_or_else(|| format!("invalid int value: {value:?}"))?;
    Ok(i64::try_from(parsed).unwrap_or(if parsed < 0 { i64::MIN } else { i64::MAX }))
}

pub fn python_float(value: &str) -> Result<f64, String> {
    pycompat::parse_float(value).ok_or_else(|| format!("invalid float value: {value:?}"))
}

#[cfg(test)]
mod argv_tests;
