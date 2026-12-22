use std::fmt::Write as _;

use serde_json::Value;

use super::repr::repr_json;

#[must_use]
pub fn lax_bool(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
        "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
        _ => None,
    }
}

#[must_use]
pub fn lax_bool_value(value: &Value) -> Option<bool> {
    boolean(value, false).ok()
}

#[must_use]
pub fn lax_int(text: &str) -> Option<i128> {
    let trimmed = text.trim();
    let whole = match trimmed.split_once('.') {
        Some((whole, fraction))
            if !fraction.is_empty() && fraction.bytes().all(|byte| byte == b'0') =>
        {
            whole
        }
        Some(_) => return None,
        None => trimmed,
    };
    super::number::ascii_int(whole)
}

#[must_use]
pub fn lax_float(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.starts_with('_') || trimmed.ends_with('_') || trimmed.contains("__") {
        return None;
    }
    trimmed.replace('_', "").parse::<f64>().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub kind: &'static str,
    pub message: &'static str,
}

const INT_TYPE: Refusal = Refusal {
    kind: "int_type",
    message: "Input should be a valid integer",
};

const FLOAT_TYPE: Refusal = Refusal {
    kind: "float_type",
    message: "Input should be a valid number",
};

const BOOL_TYPE: Refusal = Refusal {
    kind: "bool_type",
    message: "Input should be a valid boolean",
};

const BOOL_PARSING: Refusal = Refusal {
    kind: "bool_parsing",
    message: "Input should be a valid boolean, unable to interpret input",
};

pub fn integer(input: &Value, strict: bool) -> Result<i128, Refusal> {
    match input {
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                return Ok(i128::from(value));
            }
            if let Some(value) = number.as_u64() {
                return Ok(i128::from(value));
            }
            if strict {
                return Err(INT_TYPE);
            }
            integral(number.as_f64().unwrap_or(f64::NAN))
        }
        Value::Bool(value) if !strict => Ok(i128::from(*value)),
        Value::String(text) if !strict => lax_int(text).ok_or(Refusal {
            kind: "int_parsing",
            message: "Input should be a valid integer, unable to parse string as an integer",
        }),
        _ => Err(INT_TYPE),
    }
}

fn integral(value: f64) -> Result<i128, Refusal> {
    if !value.is_finite() {
        return Err(Refusal {
            kind: "finite_number",
            message: "Input should be a finite number",
        });
    }
    if value.fract() != 0.0 {
        return Err(Refusal {
            kind: "int_from_float",
            message: "Input should be a valid integer, got a number with a fractional part",
        });
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the value is finite and integral; past the i128 range it saturates"
    )]
    Ok(value as i128)
}

pub fn float(input: &Value, strict: bool) -> Result<f64, Refusal> {
    match input {
        Value::Number(number) => number.as_f64().ok_or(FLOAT_TYPE),
        Value::Bool(value) if !strict => Ok(if *value { 1.0 } else { 0.0 }),
        Value::String(text) if !strict => lax_float(text).ok_or(Refusal {
            kind: "float_parsing",
            message: "Input should be a valid number, unable to parse string as a number",
        }),
        _ => Err(FLOAT_TYPE),
    }
}

pub fn boolean(input: &Value, strict: bool) -> Result<bool, Refusal> {
    match input {
        Value::Bool(value) => Ok(*value),
        Value::Number(number) if !strict => match whole_i64(number) {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            Some(_) => Err(BOOL_PARSING),
            None => Err(BOOL_TYPE),
        },
        Value::String(text) if !strict => lax_bool(text).ok_or(BOOL_PARSING),
        _ => Err(BOOL_TYPE),
    }
}

fn whole_i64(number: &serde_json::Number) -> Option<i64> {
    if let Some(value) = number.as_i64() {
        return Some(value);
    }
    let value = number.as_f64()?;
    let bound = 9_223_372_036_854_775_808.0;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the value is whole and inside the i64 range"
    )]
    (value.fract() == 0.0 && (-bound..bound).contains(&value)).then_some(value as i64)
}

#[must_use]
pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

#[must_use]
pub fn expected_literals(values: &[Value]) -> String {
    let rendered = values.iter().map(repr_json).collect::<Vec<_>>();
    match rendered.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LineError<'a> {
    pub location: &'a str,
    pub kind: &'a str,
    pub message: &'a str,
    pub input: &'a Value,
}

#[must_use]
pub fn validation_error(title: &str, errors: &[LineError<'_>]) -> String {
    let mut rendered = format!(
        "{} validation error{} for {title}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    );
    for error in errors {
        if !error.location.is_empty() {
            rendered.push('\n');
            rendered.push_str(error.location);
        }
        let _ = write!(
            rendered,
            "\n  {} [type={}, input_value={}, input_type={}]",
            error.message,
            error.kind,
            input_value(error.input),
            type_name(error.input),
        );
    }
    rendered
}

#[must_use]
pub fn single_error(
    title: &str,
    location: &str,
    kind: &str,
    message: &str,
    input: &Value,
) -> String {
    validation_error(
        title,
        &[LineError {
            location,
            kind,
            message,
            input,
        }],
    )
}

fn input_value(input: &Value) -> String {
    let repr = repr_json(input);
    let characters = repr.chars().collect::<Vec<_>>();
    if characters.len() <= 50 {
        return repr;
    }
    let head = characters[..25].iter().collect::<String>();
    let tail = characters[characters.len() - 24..]
        .iter()
        .collect::<String>();
    format!("{head}...{tail}")
}
