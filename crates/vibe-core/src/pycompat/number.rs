use std::fmt::Write as _;

use super::numeric::decimal;

#[must_use]
pub fn repr_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    if value == 0.0 {
        return format!("{sign}0.0");
    }
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent = exponent.parse::<i32>().unwrap_or_default();
    let digits = mantissa.replace('.', "");
    let mut rendered = sign.to_owned();
    if !(-4..16).contains(&exponent) {
        let (first, rest) = digits.split_at(1.min(digits.len()));
        rendered.push_str(first);
        if !rest.is_empty() {
            rendered.push('.');
            rendered.push_str(rest);
        }
        let _ = write!(
            rendered,
            "e{}{:02}",
            if exponent < 0 { '-' } else { '+' },
            exponent.unsigned_abs()
        );
    } else if exponent < 0 {
        rendered.push_str("0.");
        for _ in 1..exponent.unsigned_abs() {
            rendered.push('0');
        }
        rendered.push_str(&digits);
    } else {
        let point = usize::try_from(exponent).unwrap_or_default() + 1;
        if digits.len() <= point {
            let _ = write!(rendered, "{digits:0<point$}.0");
        } else {
            let (whole, fraction) = digits.split_at(point);
            let _ = write!(rendered, "{whole}.{fraction}");
        }
    }
    rendered
}

#[must_use]
pub fn thousands(value: impl TryInto<i128>) -> String {
    let value = value.try_into().unwrap_or(i128::MAX);
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        grouped.push('-');
    }
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[must_use]
pub fn parse_int(text: &str) -> Option<i128> {
    ascii_int(ascii_decimals(text).trim())
}

pub(super) fn ascii_int(text: &str) -> Option<i128> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let magnitude = digits
        .bytes()
        .filter(u8::is_ascii_digit)
        .fold(0_i128, |total, digit| {
            total
                .saturating_mul(10)
                .saturating_add(i128::from(digit - b'0'))
        });
    Some(if negative { -magnitude } else { magnitude })
}

fn ascii_decimals(text: &str) -> String {
    text.chars()
        .map(|character| {
            decimal(character)
                .and_then(|digit| char::from_digit(digit, 10))
                .unwrap_or(character)
        })
        .collect()
}

#[must_use]
pub fn parse_float(text: &str) -> Option<f64> {
    let characters = ascii_decimals(text).trim().chars().collect::<Vec<_>>();
    let mut cleaned = String::with_capacity(characters.len());
    for (index, character) in characters.iter().enumerate() {
        if *character != '_' {
            cleaned.push(*character);
            continue;
        }
        let digit_before = index
            .checked_sub(1)
            .and_then(|before| characters.get(before))
            .is_some_and(char::is_ascii_digit);
        let digit_after = characters.get(index + 1).is_some_and(char::is_ascii_digit);
        if !(digit_before && digit_after) {
            return None;
        }
    }
    cleaned.parse::<f64>().ok()
}
