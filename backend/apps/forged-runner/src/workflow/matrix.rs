use anyhow::{Result, ensure};
use std::{collections::BTreeMap, fmt::Write};

const MAX_AXES: usize = 32;
pub(super) const MAX_KEY_BYTES: usize = 16 * 1024;

pub(super) type RenderedAxes = BTreeMap<String, Vec<MatrixValue>>;

#[derive(Default, Clone)]
pub(super) struct MatrixValue {
    text: String,
}

impl MatrixValue {
    pub(super) fn append(&mut self, text: &str) -> Result<()> {
        ensure!(
            text.len() <= MAX_KEY_BYTES.saturating_sub(self.text.len()),
            "matrix value is too large"
        );
        self.text.push_str(text);
        Ok(())
    }
}

pub struct Matrix<'a> {
    axes: Vec<(&'a str, &'a [MatrixValue])>,
    variants: usize,
}

impl<'a> Matrix<'a> {
    pub(super) fn expand(axes: &'a RenderedAxes, limit: usize) -> Result<Self> {
        ensure!(limit > 0, "workflow exceeds the expanded-job limit");
        let mut matrix = Self {
            axes: Vec::new(),
            variants: 1,
        };
        for (name, values) in axes {
            ensure!(
                matrix.axes.len() < MAX_AXES,
                "workflow has too many matrix axes"
            );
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

    pub fn values(&self, mut index: usize) -> impl Iterator<Item = (&str, &str)> {
        // The first sorted axis varies fastest when enumerating combinations.
        self.axes.iter().map(move |(axis, values)| {
            let value = &values[index % values.len()];
            index /= values.len();
            (*axis, value.text.as_str())
        })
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

    pub(super) fn find(&self, claimed: &str) -> Option<BTreeMap<String, String>> {
        if claimed.len() > MAX_KEY_BYTES {
            return None;
        }
        let index = (0..self.variants).find(|&index| {
            let mut suffix = claimed;
            for (position, (axis, value)) in self.values(index).enumerate() {
                let Some(rest) = suffix
                    .strip_prefix(if position == 0 { "" } else { " " })
                    .and_then(|s| s.strip_prefix(axis))
                    .and_then(|s| s.strip_prefix('='))
                    .and_then(|s| s.strip_prefix(value))
                else {
                    return false;
                };
                suffix = rest;
            }
            suffix.is_empty()
        })?;
        Some(
            self.values(index)
                .map(|(axis, value)| (axis.to_owned(), value.to_owned()))
                .collect(),
        )
    }
}
