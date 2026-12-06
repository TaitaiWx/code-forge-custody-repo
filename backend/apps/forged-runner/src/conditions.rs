use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use regex::Regex;

use crate::client::Values;

const INVALID: &str = "invalid or unsupported step condition";
const REFERENCE: &str =
    r"(?:github\.[a-z_0-9]+|env\.[A-Za-z_][A-Za-z0-9_]*|steps\.[A-Za-z0-9_-]+\.outputs\.cache-hit)";
const LITERAL: &str = r#"(?:'(?:[^']|'')*'|"(?:[^"\\]|\\.)*"|(?i:true|false))"#;

static REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{REFERENCE}$")).unwrap());
static CMP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^({REFERENCE})\s*(==|!=)\s*({LITERAL})$")).unwrap());

pub fn validate_step_condition(expression: &str) -> Result<()> {
    Context::default().evaluate(expression).map(|_| ())
}

const GITHUB_KEYS: &[&str] = &[
    "event_name",
    "ref",
    "ref_name",
    "sha",
    "repository",
    "actor",
    "run_id",
    "run_number",
    "workflow",
    "job",
];

#[derive(Default)]
pub struct Context<'a> {
    pub github: Option<&'a Values>,
    pub env: Option<&'a Values>,
    pub outputs: Option<&'a Values>,
    pub declared_cache_hits: Option<&'a std::collections::BTreeSet<String>>,
    pub failed: bool,
}

impl Context<'_> {
    pub fn evaluate(&self, expression: &str) -> Result<bool> {
        let expression = expression.trim();
        if expression.is_empty() {
            return Ok(true);
        }
        ensure!(expression.len() <= 1024, "{INVALID}");
        let expr = if let Some(inner) = expression.strip_prefix("${{") {
            inner
                .strip_suffix("}}")
                .ok_or_else(|| anyhow::anyhow!(INVALID))?
        } else {
            expression
        };
        self.evaluate_inner(expr)
    }

    fn evaluate_inner(&self, expr: &str) -> Result<bool> {
        let expr = expr.trim();
        for op in ["||", "&&"] {
            if let Some(index) = top_level_operator(expr, op)? {
                let left = self.evaluate_inner(&expr[..index])?;
                let right = self.evaluate_inner(&expr[index + 2..])?;
                return Ok(if op == "||" {
                    left || right
                } else {
                    left && right
                });
            }
        }
        if let Some(inner) = expr.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            return self.evaluate_inner(inner);
        }
        if let Some(inner) = expr.strip_prefix('!') {
            ensure!(!CMP.is_match(inner.trim()), "{INVALID}");
            return Ok(!self.evaluate_inner(inner)?);
        }
        match expr.to_ascii_lowercase().as_str() {
            "true" | "always()" => return Ok(true),
            "false" | "canceled()" => return Ok(false),
            "success()" => return Ok(!self.failed),
            "failure()" => return Ok(self.failed),
            _ => {}
        }
        if let Some(parts) = CMP.captures(expr) {
            let left = self.reference(&parts[1])?;
            let raw = &parts[3];
            let right = if raw.starts_with('\'') {
                raw[1..raw.len() - 1].replace("''", "'")
            } else if raw.starts_with('"') {
                unquote(raw)?
            } else {
                raw.to_ascii_lowercase()
            };
            return Ok((left == right) == (&parts[2] == "=="));
        }
        if REF.is_match(expr) {
            let value = self.reference(expr)?;
            return Ok(if expr.starts_with("steps.") {
                value == "true"
            } else {
                !value.is_empty()
            });
        }
        bail!("{INVALID}")
    }

    fn reference<'a>(&'a self, key: &str) -> Result<&'a str> {
        let lookup = |values: Option<&'a Values>, key: &str| {
            values
                .and_then(|values| values.get(key))
                .map_or("", String::as_str)
        };
        if let Some(name) = key.strip_prefix("env.") {
            return Ok(lookup(self.env, name));
        }
        if key.starts_with("steps.") {
            ensure!(
                self.declared_cache_hits
                    .is_none_or(|hits| hits.contains(key)),
                "{INVALID}"
            );
            return Ok(lookup(self.outputs, key));
        }
        if let Some(name) = key.strip_prefix("github.") {
            ensure!(GITHUB_KEYS.contains(&name), "{INVALID}");
            return Ok(lookup(self.github, name));
        }
        bail!("{INVALID}")
    }
}

fn top_level_operator(expr: &str, needle: &str) -> Result<Option<usize>> {
    let bytes = expr.as_bytes();
    let mut index = 0;
    let mut depth = 0;
    let mut quote = b'\0';
    let mut found = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if quote != 0 {
            if (quote == b'"' && byte == b'\\')
                || (quote == b'\'' && byte == b'\'' && bytes.get(index + 1) == Some(&b'\''))
            {
                index += 2;
                continue;
            }
            if byte == quote {
                quote = 0;
            }
        } else {
            if depth == 0 && found.is_none() && bytes[index..].starts_with(needle.as_bytes()) {
                found = Some(index);
            }
            match byte {
                b'\'' | b'"' => quote = byte,
                b'(' => depth += 1,
                b')' => {
                    ensure!(depth > 0, "{INVALID}");
                    depth -= 1;
                }
                _ => {}
            }
        }
        index += 1;
    }
    ensure!(depth == 0 && quote == 0, "{INVALID}");
    Ok(found)
}

fn unquote(text: &str) -> Result<String> {
    let mut iter = text[1..text.len() - 1].chars();
    let mut out = Vec::new();
    while let Some(value) = iter.next() {
        if value != '\\' {
            let mut encoded = [0; 4];
            out.extend_from_slice(value.encode_utf8(&mut encoded).as_bytes());
            continue;
        }
        let escape = iter.next().ok_or_else(|| anyhow::anyhow!(INVALID))?;
        let ch = match escape {
            'a' => 7,
            'b' => 8,
            'f' => 12,
            'n' => b'\n',
            'r' => b'\r',
            't' => b'\t',
            'v' => 11,
            '\\' | '"' => escape as u8,
            '0'..='7' | 'x' | 'u' | 'U' => {
                let (length, radix, mut number) = match escape {
                    'x' => (2, 16, 0),
                    'u' => (4, 16, 0),
                    'U' => (8, 16, 0),
                    _ => (2, 8, escape.to_digit(8).unwrap()),
                };
                for _ in 0..length {
                    let digit = iter.next().and_then(|ch| ch.to_digit(radix));
                    number = number * radix + digit.ok_or_else(|| anyhow::anyhow!(INVALID))?;
                }
                if matches!(escape, 'u' | 'U') {
                    let ch = char::from_u32(number).ok_or_else(|| anyhow::anyhow!(INVALID))?;
                    let mut encoded = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
                    continue;
                }
                ensure!(number <= 255, "{INVALID}");
                number as u8
            }
            _ => bail!("{INVALID}"),
        };
        out.push(ch);
    }
    match String::from_utf8(out) {
        Ok(value) => Ok(value),
        Err(_) => bail!("{INVALID}"),
    }
}
