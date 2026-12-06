mod emit;
mod legacy_scalar;
mod tree;

use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
};

use anyhow::{Context, Result, bail, ensure};
use serde::de::DeserializeOwned;
use serde_yaml::Value;

use super::{
    RunnerSelector,
    matrix::{MatrixValue, RenderedAxes},
};
use tree::{Kind, Mapping, Node, NodeRef, Scalar};

pub(super) use legacy_scalar::format_float;

pub(super) const MAX_WORKFLOW_BYTES: usize = 1024 * 1024;

pub struct WorkflowYaml<'a> {
    source: Cow<'a, [u8]>,
    root: NodeRef,
    document: Value,
}

impl<'a> WorkflowYaml<'a> {
    pub fn parse(source: &'a [u8]) -> Result<Self> {
        ensure!(
            source.len() <= MAX_WORKFLOW_BYTES,
            "workflow YAML exceeds the input limit"
        );
        let parsed = tree::parse(source)?;
        let source = if parsed.needs_normalization {
            Cow::Owned(emit::normalize(&parsed.root)?)
        } else {
            Cow::Borrowed(source)
        };
        let document = serde_yaml::from_slice(&source).context("parse workflow YAML")?;
        Ok(Self {
            source,
            root: parsed.root,
            document,
        })
    }

    pub fn document(&self) -> &Value {
        &self.document
    }

    pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_yaml::from_slice(&self.source)?)
    }

    /// Typed string maps use the lexical view. Keep legacy YAML whose
    /// untyped trigger or gate changes type during normalization on its
    /// compatibility scheduler.
    pub fn planning_values_supported(&self) -> bool {
        if !self.trigger_values_supported() {
            return false;
        }
        let Some(jobs) = self.root.field("jobs") else {
            return true;
        };
        let Kind::Mapping(jobs) = &jobs.kind else {
            return false;
        };
        jobs.entries.iter().all(|(_, job)| {
            ["needs", "environment"]
                .into_iter()
                .all(|field| job.field(field).is_none_or(untyped_value_supported))
        })
    }

    pub fn trigger_values_supported(&self) -> bool {
        self.root.field("on").is_none_or(untyped_value_supported)
    }

    pub(super) fn runner_selector(&self, job: &str) -> Result<RunnerSelector> {
        let Some(selector) = self
            .root
            .field("jobs")
            .and_then(|jobs| jobs.field(job))
            .and_then(|job| job.field("runs-on"))
        else {
            return Ok(RunnerSelector::Default);
        };
        match &selector.kind {
            Kind::Scalar(label) => {
                match legacy_scalar::resolve(&label.text, label.tag_name(), label.plain)? {
                    None => Ok(RunnerSelector::Name(label.text.clone())),
                    Some(legacy_scalar::Scalar::Null) => Ok(RunnerSelector::Default),
                    Some(_) => bail!("runner selector must be a string or a list of labels"),
                }
            }
            Kind::Sequence(values) => {
                let mut labels = Vec::new();
                for value in values {
                    // The Go planner treats only string items as runner labels.
                    // Preserve quoted numerals while ignoring unquoted scalars.
                    if let Kind::Scalar(label) = &value.kind
                        && legacy_scalar::resolve(&label.text, label.tag_name(), label.plain)?
                            .is_none()
                    {
                        labels.push(label.text.clone());
                    }
                }
                ensure!(
                    values.is_empty() || labels.iter().any(|label| !label.trim().is_empty()),
                    "runner label list has no nonempty strings"
                );
                Ok(RunnerSelector::Labels(labels))
            }
            _ => bail!("runner selector must be a string or a list of labels"),
        }
    }

    pub(super) fn timeout_minutes(&self, job: &str) -> Result<i64> {
        let Some(timeout) = self
            .root
            .field("jobs")
            .and_then(|jobs| jobs.field(job))
            .and_then(|job| job.field("timeout-minutes"))
        else {
            return Ok(0);
        };
        let Kind::Scalar(scalar) = &timeout.kind else {
            bail!("job {job:?} requires a numeric timeout-minutes");
        };
        use legacy_scalar::Scalar as Number;
        match legacy_scalar::resolve(&scalar.text, scalar.tag_name(), scalar.plain)? {
            Some(Number::Null) => Ok(0),
            Some(Number::Signed(value)) => Ok(value),
            Some(Number::Unsigned(value)) => Ok(i64::try_from(value)?),
            Some(Number::Float(value))
                if (i64::MIN as f64..-(i64::MIN as f64)).contains(&value) =>
            {
                Ok(value as i64)
            }
            _ => bail!("job {job:?} requires a numeric timeout-minutes"),
        }
    }

    pub(super) fn legacy_matrix_axes(&self, job: &str) -> Result<RenderedAxes> {
        let Some(matrix) = self
            .root
            .field("jobs")
            .and_then(|jobs| jobs.field(job))
            .and_then(|job| job.field("strategy"))
            .and_then(|strategy| strategy.field("matrix"))
        else {
            return Ok(BTreeMap::new());
        };
        let mut axes = BTreeMap::new();
        match &matrix.kind {
            Kind::Mapping(mapping) => {
                for (key, value) in &mapping.entries {
                    let name = scalar_key(key)?;
                    let Kind::Sequence(values) = &value.kind else {
                        bail!("matrix axis {name:?} requires a sequence");
                    };
                    let rendered = values
                        .iter()
                        .map(|value| {
                            let mut text = MatrixValue::default();
                            append_matrix_value(value, &mut text)?;
                            Ok(text)
                        })
                        .collect::<Result<_>>()?;
                    ensure!(
                        axes.insert(name.to_owned(), rendered).is_none(),
                        "duplicate matrix axis"
                    );
                }
            }
            Kind::Scalar(scalar) if legacy_value(scalar)?.as_deref() == Some("<nil>") => (),
            _ => bail!("workflow matrix requires a mapping"),
        }
        Ok(axes)
    }
}

fn untyped_value_supported(node: &Node) -> bool {
    match &node.kind {
        Kind::Scalar(scalar) => !scalar.emit_as_string,
        Kind::Sequence(items) => items.iter().all(|item| untyped_value_supported(item)),
        Kind::Mapping(mapping) => mapping.explicit().iter().all(|(key, value)| {
            matches!(&key.kind, Kind::Scalar(scalar) if matches!(legacy_value(scalar), Ok(None)))
                && untyped_value_supported(value)
        }) && mapping
            .merge
            .as_deref()
            .is_none_or(untyped_value_supported),
    }
}

fn scalar_key(node: &Node) -> Result<&str> {
    match &node.kind {
        Kind::Scalar(scalar) => Ok(&scalar.text),
        _ => bail!("workflow matrix requires scalar keys"),
    }
}

fn legacy_value(scalar: &Scalar) -> Result<Option<String>> {
    legacy_scalar::render(&scalar.text, scalar.tag_name(), scalar.plain)
}

fn append_matrix_value(node: &Node, output: &mut MatrixValue) -> Result<()> {
    match &node.kind {
        Kind::Scalar(scalar) => {
            if let Some(resolved) =
                legacy_scalar::resolve(&scalar.text, scalar.tag_name(), scalar.plain)?
            {
                output.append(&resolved.render(), resolved.has_numeric_zone())?;
            } else {
                output.append(&scalar.text, false)?;
            }
        }
        Kind::Sequence(items) => {
            output.append("[", false)?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.append(" ", false)?;
                }
                append_matrix_value(item, output)?;
            }
            output.append("]", false)?;
        }
        Kind::Mapping(mapping) => {
            let mut entries = Vec::new();
            collect_matrix_entries(mapping, false, &mut HashSet::new(), &mut entries)?;
            if let Some((first, _)) = entries.first() {
                // Go's heterogeneous map ordering depends on its process's
                // runtime type addresses. Homogeneous maps have stable keys.
                ensure!(
                    entries.iter().all(
                        |(key, _)| std::mem::discriminant(key) == std::mem::discriminant(first)
                    ),
                    "matrix value mapping uses mixed key types"
                );
            }
            entries.sort_by(|(left, _), (right, _)| left.compare(right));
            output.append("map[", false)?;
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.append(" ", false)?;
                }
                output.append(&key.render(), false)?;
                output.append(":", false)?;
                append_matrix_value(value, output)?;
            }
            output.append("]", false)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum MatrixMapKey<'a> {
    Text(&'a str),
    Signed(i64),
    Unsigned(u64),
    Float(u64),
    Bool(bool),
    Null,
}

impl<'a> MatrixMapKey<'a> {
    fn from_node(node: &'a Node) -> Result<Self> {
        let Kind::Scalar(scalar) = &node.kind else {
            bail!("matrix value mapping requires scalar keys");
        };
        use legacy_scalar::Scalar as Value;
        Ok(
            match legacy_scalar::resolve(&scalar.text, scalar.tag_name(), scalar.plain)? {
                None => Self::Text(&scalar.text),
                Some(Value::Signed(value)) => Self::Signed(value),
                Some(Value::Unsigned(value)) => Self::Unsigned(value),
                Some(Value::Float(value)) if !value.is_nan() => {
                    Self::Float((if value == 0.0 { 0.0 } else { value }).to_bits())
                }
                Some(Value::Bool(value)) => Self::Bool(value),
                Some(Value::Null) => Self::Null,
                Some(_) => bail!("unsupported type for matrix value mapping key"),
            },
        )
    }

    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Text(left), Self::Text(right)) => left.cmp(right),
            (Self::Signed(left), Self::Signed(right)) => left.cmp(right),
            (Self::Unsigned(left), Self::Unsigned(right)) => left.cmp(right),
            (Self::Float(left), Self::Float(right)) => {
                f64::from_bits(*left).total_cmp(&f64::from_bits(*right))
            }
            (Self::Bool(left), Self::Bool(right)) => left.cmp(right),
            _ => Ordering::Equal,
        }
    }

    fn render(self) -> Cow<'a, str> {
        match self {
            Self::Text(value) => Cow::Borrowed(value),
            Self::Null => Cow::Borrowed("<nil>"),
            Self::Signed(value) => Cow::Owned(value.to_string()),
            Self::Unsigned(value) => Cow::Owned(value.to_string()),
            Self::Float(value) => Cow::Owned(format_float(f64::from_bits(value))),
            Self::Bool(value) => Cow::Owned(value.to_string()),
        }
    }
}

fn collect_matrix_entries<'a>(
    mapping: &'a Mapping,
    inherited: bool,
    seen: &mut HashSet<MatrixMapKey<'a>>,
    entries: &mut Vec<(MatrixMapKey<'a>, &'a Node)>,
) -> Result<()> {
    // Go assigns explicit entries in order, then fills through each merge
    // source in order without replacing a key it has already seen.
    let explicit = mapping.explicit();
    for index in 0..explicit.len() {
        let index = if inherited {
            index
        } else {
            explicit.len() - 1 - index
        };
        let (key, value) = &explicit[index];
        let key = MatrixMapKey::from_node(key)?;
        if seen.insert(key) {
            entries.push((key, value));
        }
    }
    if let Some(defaults) = &mapping.merge {
        match &defaults.kind {
            Kind::Mapping(defaults) => collect_matrix_entries(defaults, true, seen, entries)?,
            Kind::Sequence(sources) => {
                for source in sources {
                    let Kind::Mapping(defaults) = &source.kind else {
                        bail!("invalid YAML merge source");
                    };
                    collect_matrix_entries(defaults, true, seen, entries)?;
                }
            }
            Kind::Scalar(_) => bail!("invalid YAML merge source"),
        }
    }
    Ok(())
}
