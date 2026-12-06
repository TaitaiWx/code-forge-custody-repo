use std::{borrow::Cow, sync::LazyLock};

use anyhow::{Result, bail, ensure};
use regex::Regex;

const TAG_PREFIX: &str = "tag:yaml.org,2002:";

/// Format a resolved Go planner matrix scalar with the equivalent of `%v`.
pub(super) fn render(text: &str, tag: Option<&str>, plain: bool) -> Result<Option<String>> {
    Ok(resolve(text, tag, plain)?.map(|value| value.render()))
}

/// Decode an untyped matrix scalar. `None` means it retains its original text.
pub(super) fn resolve(text: &str, tag: Option<&str>, plain: bool) -> Result<Option<Scalar>> {
    let tag = match tag {
        Some(tag) => match tag.strip_prefix(TAG_PREFIX) {
            Some("str") => return Ok(None),
            Some(tag @ ("null" | "bool" | "int" | "float" | "timestamp")) => Some(tag),
            _ => bail!("unsupported explicit YAML scalar tag in workflow matrix"),
        },
        None if !plain => return Ok(None),
        None => None,
    };
    let value = resolve_value(text, matches!(tag, None | Some("timestamp")));
    if let Some(tag) = tag {
        // Go promotes signed integers for an explicit float tag. Numbers
        // that resolve to uint64 without a sign do not take this path.
        if tag == "float"
            && let Some(Scalar::Signed(value)) = &value
        {
            return Ok(Some(Scalar::Float(*value as f64)));
        }
        ensure!(
            value.as_ref().is_some_and(|value| value.tag() == tag),
            "invalid value for explicit YAML {tag} tag in workflow matrix"
        );
    }
    Ok(value)
}

pub(super) enum Scalar {
    Null,
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    Float(f64),
    Timestamp { value: String, numeric_zone: bool },
}

impl Scalar {
    fn tag(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Signed(_) | Self::Unsigned(_) => "int",
            Self::Float(_) => "float",
            Self::Timestamp { .. } => "timestamp",
        }
    }

    pub(super) fn render(&self) -> String {
        match self {
            Self::Null => "<nil>".to_owned(),
            Self::Bool(value) => value.to_string(),
            Self::Signed(value) => value.to_string(),
            Self::Unsigned(value) => value.to_string(),
            Self::Float(value) => format_float(*value),
            Self::Timestamp { value, .. } => value.clone(),
        }
    }

    pub(super) fn has_numeric_zone(&self) -> bool {
        matches!(
            self,
            Self::Timestamp {
                numeric_zone: true,
                ..
            }
        )
    }
}

static DECIMAL_FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[+-]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][+-]?[0-9]+)?\z")
        .expect("valid YAML decimal expression")
});
static LEADING_DOT_FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A\.[0-9](?:_?[0-9])*(?:[eE][+-]?[0-9](?:_?[0-9])*)?\z")
        .expect("valid YAML leading-dot decimal expression")
});

fn resolve_value(text: &str, allow_timestamp: bool) -> Option<Scalar> {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Some(Scalar::Null),
        "true" | "True" | "TRUE" => return Some(Scalar::Bool(true)),
        "false" | "False" | "FALSE" => return Some(Scalar::Bool(false)),
        ".nan" | ".NaN" | ".NAN" => return Some(Scalar::Float(f64::NAN)),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => {
            return Some(Scalar::Float(f64::INFINITY));
        }
        "-.inf" | "-.Inf" | "-.INF" => return Some(Scalar::Float(f64::NEG_INFINITY)),
        _ => {}
    }
    match text.as_bytes().first()? {
        b'.' if LEADING_DOT_FLOAT.is_match(text) => finite_float(&without_underscores(text)),
        b'0'..=b'9' | b'+' | b'-' => {
            if allow_timestamp && let Some(timestamp) = parse_timestamp(text) {
                return Some(timestamp);
            }
            let text = without_underscores(text);
            if let Some(integer) = parse_integer(&text) {
                return Some(integer);
            }
            if DECIMAL_FLOAT.is_match(&text)
                && let Some(value) = finite_float(&text)
            {
                return Some(value);
            }
            // Go also retries lower-case binary and octal prefixes with a
            // fixed radix, which accepts a sign immediately after the prefix.
            let (digits, radix) = if let Some(digits) = text.strip_prefix("0b") {
                (digits, 2)
            } else {
                (text.strip_prefix("0o")?, 8)
            };
            i64::from_str_radix(digits, radix).ok().map(Scalar::Signed)
        }
        _ => None,
    }
}

fn without_underscores(text: &str) -> Cow<'_, str> {
    if text.contains('_') {
        Cow::Owned(text.replace('_', ""))
    } else {
        Cow::Borrowed(text)
    }
}

fn parse_integer(text: &str) -> Option<Scalar> {
    let (sign, digits) = match text.as_bytes() {
        [sign @ (b'+' | b'-'), ..] => (Some(*sign), &text[1..]),
        _ => (None, text),
    };
    let (radix, digits) = match digits.as_bytes() {
        [b'0', b'b' | b'B', _, ..] => (2, &digits[2..]),
        [b'0', b'o' | b'O', _, ..] => (8, &digits[2..]),
        [b'0', b'x' | b'X', _, ..] => (16, &digits[2..]),
        [b'0', _, ..] => (8, &digits[1..]),
        _ => (10, digits),
    };
    if digits.starts_with(['+', '-']) {
        return None;
    }
    let magnitude = u64::from_str_radix(digits, radix).ok()?;
    let signed = match sign {
        Some(b'-') => -i128::from(magnitude),
        _ => i128::from(magnitude),
    };
    match i64::try_from(signed) {
        Ok(value) => Some(Scalar::Signed(value)),
        Err(_) if sign.is_none() => Some(Scalar::Unsigned(magnitude)),
        Err(_) => None,
    }
}

fn finite_float(text: &str) -> Option<Scalar> {
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Scalar::Float)
}

pub(in crate::workflow) fn format_float(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Inf"
        } else {
            "+Inf"
        }
        .into();
    }
    if value == 0.0 || (0.0001..1_000_000.0).contains(&value.abs()) {
        return value.to_string();
    }
    let scientific = format!("{value:e}");
    let (significand, exponent) = scientific
        .split_once('e')
        .expect("scientific notation includes an exponent");
    let exponent: i32 = exponent
        .parse()
        .expect("scientific notation has a numeric exponent");
    format!("{significand}e{exponent:+03}")
}

static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A([0-9]{4})-([0-9]{1,2})-([0-9]{1,2})",
        r"(?:([Tt]| +)([0-9]{1,2}):([0-9]{1,2}):([0-9]{1,2})",
        r"(?:[.,]([0-9]+))?(Z|[+-][0-9]{2}:[0-9]{2})?)?\z"
    ))
    .expect("valid YAML timestamp expression")
});

fn parse_timestamp(text: &str) -> Option<Scalar> {
    let captures = TIMESTAMP.captures(text)?;
    let number = |index| {
        captures
            .get(index)
            .and_then(|value| value.as_str().parse::<i32>().ok())
    };
    let year = number(1)?;
    let month = number(2)?;
    let day = number(3)?;
    let hour = number(5).unwrap_or_default();
    let minute = number(6).unwrap_or_default();
    let second = number(7).unwrap_or_default();
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + i32::from(leap),
        _ => return None,
    };
    if !(1..=month_days).contains(&day) || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let zoned = captures
        .get(4)
        .is_some_and(|separator| matches!(separator.as_str(), "T" | "t"));
    let offset = captures.get(9).map(|offset| offset.as_str());
    if zoned != offset.is_some() {
        return None;
    }
    let fraction = captures.get(8).map_or("", |value| {
        let digits = value.as_str();
        digits[..digits.len().min(9)].trim_end_matches('0')
    });
    let fraction_dot = if fraction.is_empty() { "" } else { "." };
    // Use a fixed zone for numeric offsets. The legacy Go key may instead
    // contain the old planner host's local abbreviation for the same offset.
    let (zone, numeric_zone) = match offset {
        None | Some("Z") => ("+0000 UTC".to_owned(), false),
        Some(offset) => {
            let numeric = numeric_offset(offset)?;
            (format!("{numeric} {numeric}"), true)
        }
    };
    Some(Scalar::Timestamp {
        value: format!(
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}{fraction_dot}{fraction} {zone}"
        ),
        numeric_zone,
    })
}

fn numeric_offset(text: &str) -> Option<String> {
    let hours: i32 = text[1..3].parse().ok()?;
    let minutes: i32 = text[4..6].parse().ok()?;
    if hours > 24 || minutes > 60 {
        return None;
    }
    let mut offset = hours * 60 + minutes;
    if text.starts_with('-') {
        offset = -offset;
    }
    let sign = if offset < 0 { '-' } else { '+' };
    let magnitude = offset.abs();
    Some(format!("{sign}{:02}{:02}", magnitude / 60, magnitude % 60))
}
