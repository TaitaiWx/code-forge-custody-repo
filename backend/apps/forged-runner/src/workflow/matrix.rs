use std::{borrow::Cow, collections::BTreeMap, fmt::Write, ops::Range};

use anyhow::{Result, ensure};
use yaml_serde::Value;

use super::yaml::format_float;

const MAX_AXES: usize = 32;
pub(super) const MAX_KEY_BYTES: usize = 16 * 1024;

pub(super) type RenderedAxes = BTreeMap<String, Vec<MatrixValue>>;

#[derive(Default, Clone)]
pub(super) struct MatrixValue {
    text: String,
    numeric_zones: Vec<Range<usize>>,
}

impl MatrixValue {
    pub(super) fn append(&mut self, text: &str, numeric_zone: bool) -> Result<()> {
        ensure!(
            text.len() <= MAX_KEY_BYTES.saturating_sub(self.text.len()),
            "matrix value is too large"
        );
        if numeric_zone {
            let (before_name, name) = text
                .rsplit_once(' ')
                .expect("numeric timestamp includes its zone");
            let start = self.text.len() + before_name.len() + 1;
            self.numeric_zones.push(start..start + name.len());
        }
        self.text.push_str(text);
        Ok(())
    }

    fn match_prefix<'a>(&self, input: &'a str) -> Option<&'a str> {
        let mut suffix = input;
        let mut previous = 0;
        for zone in &self.numeric_zones {
            suffix = suffix.strip_prefix(&self.text[previous..zone.start])?;
            // A stored matrix key may include a local timezone abbreviation
            // for this offset; allow that token to vary after the exact
            // clock value and numeric offset from the frozen workflow.
            let length = suffix
                .bytes()
                .take_while(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'_' | b'.')
                })
                .count();
            if !(1..=32).contains(&length) {
                return None;
            }
            suffix = &suffix[length..];
            previous = zone.end;
        }
        suffix.strip_prefix(&self.text[previous..])
    }
}

pub struct Matrix<'a> {
    axes: Vec<(&'a str, Cow<'a, [MatrixValue]>)>,
    variants: usize,
}

impl<'a> Matrix<'a> {
    pub(super) fn expand(axes: &'a RenderedAxes, limit: usize) -> Result<Self> {
        Self::from_axes(
            axes.iter()
                .map(|(name, values)| Ok((name.as_str(), Cow::Borrowed(values.as_slice())))),
            limit,
        )
    }

    pub(super) fn from_rust_values(
        axes: Option<&'a BTreeMap<String, Vec<Value>>>,
        limit: usize,
    ) -> Result<Self> {
        Self::from_axes(
            axes.into_iter().flatten().map(|(name, values)| {
                let values = values
                    .iter()
                    .map(|value| {
                        Ok(MatrixValue {
                            text: render_value(value)?,
                            numeric_zones: Vec::new(),
                        })
                    })
                    .collect::<Result<_>>()?;
                Ok((name.as_str(), Cow::Owned(values)))
            }),
            limit,
        )
    }

    fn from_axes(
        axes: impl Iterator<Item = Result<(&'a str, Cow<'a, [MatrixValue]>)>>,
        limit: usize,
    ) -> Result<Self> {
        ensure!(limit > 0, "workflow exceeds the expanded-job limit");
        let mut matrix = Self {
            axes: Vec::new(),
            variants: 1,
        };
        for axis in axes {
            ensure!(
                matrix.axes.len() < MAX_AXES,
                "workflow has too many matrix axes"
            );
            let (name, values) = axis?;
            ensure!(!values.is_empty(), "matrix axis {name:?} has no values");
            ensure!(
                matrix.variants <= limit / values.len(),
                "workflow exceeds the expanded-job limit"
            );
            matrix.variants *= values.len();
            matrix.axes.push((name, values));
        }
        Ok(matrix)
    }

    pub fn variants(&self) -> usize {
        self.variants
    }

    fn combination(&self, mut index: usize) -> impl Iterator<Item = (&str, &MatrixValue)> {
        // The first sorted axis varies fastest when enumerating combinations.
        self.axes.iter().map(move |(axis, values)| {
            let value = &values[index % values.len()];
            index /= values.len();
            (*axis, value)
        })
    }

    pub fn values(&self, index: usize) -> impl Iterator<Item = (&str, &str)> {
        self.combination(index)
            .map(|(axis, value)| (axis, value.text.as_str()))
    }

    pub fn key(&self, index: usize) -> Option<String> {
        let bytes = self
            .values(index)
            .map(|(axis, value)| axis.len() + value.len() + 2)
            .sum::<usize>()
            .saturating_sub(1);
        if bytes > MAX_KEY_BYTES {
            return None;
        }
        let mut key = String::with_capacity(bytes);
        for (axis, value) in self.values(index) {
            if !key.is_empty() {
                key.push(' ');
            }
            write!(key, "{axis}={value}").ok()?;
        }
        Some(key)
    }

    pub fn matching_values<'key>(
        &'key self,
        index: usize,
        claimed: &'key str,
    ) -> Option<Vec<(&'key str, &'key str)>> {
        let mut suffix = claimed;
        let mut matched = Vec::with_capacity(self.axes.len());
        for (position, (axis, value)) in self.combination(index).enumerate() {
            if position != 0 {
                suffix = suffix.strip_prefix(' ')?;
            }
            let input = suffix.strip_prefix(axis)?.strip_prefix('=')?;
            suffix = value.match_prefix(input)?;
            let value = &input[..input.len() - suffix.len()];
            matched.push((axis, value));
        }
        suffix.is_empty().then_some(matched)
    }

    pub(super) fn find(&self, claimed: &str) -> Option<BTreeMap<String, String>> {
        let matched = (0..self.variants).find_map(|index| self.matching_values(index, claimed))?;
        Some(
            matched
                .into_iter()
                .map(|(axis, value)| (axis.to_owned(), value.to_owned()))
                .collect(),
        )
    }
}

fn render_value(value: &Value) -> Result<String> {
    Ok(match value {
        Value::Null => "<nil>".into(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) if value.is_i64() || value.is_u64() => value.to_string(),
        Value::Number(value) => {
            format_float(value.as_f64().expect("YAML numbers are integral or float"))
        }
        Value::String(value) => value.clone(),
        Value::Sequence(values) => {
            let values = values
                .iter()
                .map(render_value)
                .collect::<Result<Vec<_>>>()?;
            format!("[{}]", values.join(" "))
        }
        Value::Mapping(values) => {
            let mut entries = values
                .iter()
                .map(|(key, value)| Ok((render_value(key)?, render_value(value)?)))
                .collect::<Result<Vec<_>>>()?;
            entries.sort_unstable();
            let fields = entries
                .into_iter()
                .map(|(key, value)| format!("{key}:{value}"))
                .collect::<Vec<_>>();
            format!("map[{}]", fields.join(" "))
        }
        Value::Tagged(_) => anyhow::bail!("explicit YAML tags are unsupported in matrix values"),
    })
}
