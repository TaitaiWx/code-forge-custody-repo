use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use serde::{
    Deserialize, Deserializer,
    de::{Error, IgnoredAny},
};
use serde_yaml::Value;

use crate::{
    ServiceLevel,
    client::Values,
    conditions,
    service_options::{ServiceArguments, parse_service_options},
};

use super::{Matrix, WorkflowYaml, matrix::RenderedAxes};

pub const MAX_WORKFLOW_JOBS: usize = 1024;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct WorkflowDefinition {
    #[serde(rename = "name")]
    _name: Option<String>,
    pub on: Value,
    #[serde(deserialize_with = "bool_value")]
    pub schedule_catch_up: bool,
    #[serde(deserialize_with = "string_values")]
    pub env: Values,
    pub jobs: BTreeMap<String, WorkflowJob>,
    #[serde(flatten)]
    extra: BTreeMap<String, IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct WorkflowJob {
    #[serde(rename = "name")]
    _name: Option<String>,
    #[serde(rename = "if", deserialize_with = "present")]
    conditional: bool,
    #[serde(deserialize_with = "string_value")]
    when: String,
    pub needs: Value,
    #[serde(rename = "runs-on")]
    _runs_on_yaml: IgnoredAny,
    #[serde(skip)]
    pub runs_on: Option<RunnerSelector>,
    #[serde(deserialize_with = "string_value")]
    pub image: String,
    pub environment: Value,
    strategy: Option<Strategy>,
    #[serde(skip)]
    go_axes: Option<RenderedAxes>,
    #[serde(deserialize_with = "string_values")]
    pub env: Values,
    pub steps: Vec<Step>,
    #[serde(rename = "timeout-minutes")]
    _timeout_minutes_yaml: IgnoredAny,
    #[serde(skip)]
    pub timeout_minutes: i64,
    #[serde(deserialize_with = "null_default")]
    pub services: BTreeMap<String, Service>,
    #[serde(flatten)]
    extra: BTreeMap<String, IgnoredAny>,
}

pub enum RunnerSelector {
    Default,
    Name(String),
    Labels(Vec<String>),
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Strategy {
    #[serde(deserialize_with = "null_default")]
    matrix: BTreeMap<String, Vec<Value>>,
    #[serde(flatten)]
    extra: BTreeMap<String, IgnoredAny>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Step {
    #[serde(deserialize_with = "string_value")]
    pub name: String,
    #[serde(deserialize_with = "string_value")]
    pub id: String,
    #[serde(rename = "if", deserialize_with = "string_value")]
    pub condition: String,
    #[serde(deserialize_with = "string_value")]
    pub run: String,
    #[serde(deserialize_with = "string_value")]
    pub uses: String,
    #[serde(deserialize_with = "string_values")]
    pub env: Values,
    #[serde(deserialize_with = "string_values")]
    pub with: Values,
    #[serde(deserialize_with = "string_value")]
    pub working_directory: String,
    #[serde(deserialize_with = "string_value")]
    pub shell: String,
    #[serde(deserialize_with = "bool_value")]
    pub continue_on_error: bool,
    #[serde(skip)]
    pub condition_group: Option<usize>,
    #[serde(flatten)]
    extra: BTreeMap<String, IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Service {
    #[serde(deserialize_with = "string_value")]
    pub image: String,
    #[serde(deserialize_with = "string_values")]
    pub env: Values,
    #[serde(deserialize_with = "string_value")]
    pub options: String,
    #[serde(deserialize_with = "null_default")]
    ports: Vec<Option<String>>,
    #[serde(flatten)]
    extra: BTreeMap<String, IgnoredAny>,
}

impl Service {
    pub(crate) fn argument_spec(&self) -> Result<ServiceArguments> {
        parse_service_options(&self.options, &self.ports)
    }
}

impl Step {
    pub(super) fn has_action(&self) -> bool {
        self.run.trim().is_empty() != self.uses.trim().is_empty()
    }
}

impl WorkflowDefinition {
    pub fn decode(yaml: &WorkflowYaml<'_>) -> Result<Self> {
        let mut definition: Self = yaml.deserialize()?;
        definition.validate()?;
        for (name, job) in &mut definition.jobs {
            job.timeout_minutes = yaml.timeout_minutes(name)?;
            job.runs_on = yaml.runner_selector(name).ok();
            job.go_axes = yaml.legacy_matrix_axes(name).ok();
        }
        Ok(definition)
    }

    /// Preserve extensions understood by this planner. A Runner may also
    /// receive older jobs whose schedulers ignored extra YAML fields.
    pub fn supports_planning(&self) -> bool {
        self.extra
            .keys()
            .all(|key| matches!(key.as_str(), "description" | "run-name"))
            && self.jobs.values().all(WorkflowJob::supports_planning)
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.jobs.is_empty(), "workflow has no jobs");
        let mut total = 0usize;
        for (name, job) in &self.jobs {
            ensure!(
                !job.conditional,
                "job {name:?} uses an unsupported job-level if condition"
            );
            ensure!(
                matches!(
                    job.when.trim().to_ascii_lowercase().as_str(),
                    "" | "on_success" | "manual"
                ),
                "job {name:?} uses unsupported when value {:?}",
                job.when
            );
            ensure!(!job.steps.is_empty(), "job {name:?} has no steps");
            validate_step_conditions(&job.steps).with_context(|| format!("job {name:?}"))?;
            let mut count = 1usize;
            if let Some(strategy) = &job.strategy {
                for (axis, values) in &strategy.matrix {
                    ensure!(!values.is_empty(), "matrix axis {axis:?} has no values");
                    ensure!(
                        count <= (MAX_WORKFLOW_JOBS - total) / values.len(),
                        "workflow exceeds the {MAX_WORKFLOW_JOBS} expanded-job limit"
                    );
                    count *= values.len();
                }
            }
            ensure!(
                count <= MAX_WORKFLOW_JOBS - total,
                "workflow exceeds the {MAX_WORKFLOW_JOBS} expanded-job limit"
            );
            total += count;
        }
        let mut visited = BTreeSet::new();
        let mut active = BTreeSet::new();
        for name in self.jobs.keys() {
            self.visit(name, &mut visited, &mut active)?;
        }
        Ok(())
    }

    fn visit<'a>(
        &'a self,
        name: &'a str,
        visited: &mut BTreeSet<&'a str>,
        active: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        if visited.contains(name) {
            return Ok(());
        }
        ensure!(
            active.insert(name),
            "cyclic job dependency involving {name:?}"
        );
        let job = self
            .jobs
            .get(name)
            .with_context(|| format!("unknown job {name:?} in dependency list"))?;
        match &job.needs {
            Value::Null => {}
            Value::String(dependency) if dependency.is_empty() => {}
            Value::String(dependency) => self.visit(dependency, visited, active)?,
            Value::Sequence(needs) => {
                for dependency in needs {
                    self.visit(
                        dependency.as_str().with_context(|| {
                            format!("job {name:?} requires string dependency names")
                        })?,
                        visited,
                        active,
                    )?;
                }
            }
            _ => bail!("job {name:?} requires a dependency name or a list of names"),
        }
        active.remove(name);
        visited.insert(name);
        Ok(())
    }
}

impl WorkflowJob {
    pub fn plan_matrix(&self, limit: usize) -> Result<Matrix<'_>> {
        let axes = self
            .go_axes
            .as_ref()
            .context("matrix values cannot be represented")?;
        Matrix::expand(axes, limit)
    }

    pub fn rust_matrix(&self, limit: usize) -> Result<Matrix<'_>> {
        let axes = self.strategy.as_ref().map(|strategy| &strategy.matrix);
        Matrix::from_rust_values(axes, limit)
    }

    pub fn manual(&self) -> bool {
        self.when.trim().eq_ignore_ascii_case("manual")
    }

    pub fn service_level(&self) -> Result<ServiceLevel> {
        let mut level = ServiceLevel::Basic;
        for (name, service) in &self.services {
            let arguments = service
                .argument_spec()
                .with_context(|| format!("service {name:?}"))?;
            level = level.max(arguments.level());
        }
        Ok(level)
    }

    fn supports_planning(&self) -> bool {
        self.extra.keys().all(|key| key == "description")
            && self
                .strategy
                .as_ref()
                .is_none_or(|strategy| strategy.extra.is_empty())
            && self
                .steps
                .iter()
                .all(|step| step.extra.keys().all(|key| key == "description") && step.has_action())
            && self
                .services
                .values()
                .all(|service| service.extra.is_empty())
    }

    pub(super) fn matrix(&self, claimed: &str) -> Result<Values> {
        if let Ok(matrix) = self.plan_matrix(MAX_WORKFLOW_JOBS)
            && let Some(values) = matrix.find(claimed)
        {
            return Ok(values);
        }
        // Accept keys from Rust pipelines written before Go-style scalar
        // resolution, using the same bounded source and axis order.
        self.rust_matrix(MAX_WORKFLOW_JOBS)?
            .find(claimed)
            .context("claimed matrix variant is missing from its workflow")
    }
}

pub(super) fn validate_step_conditions(steps: &[Step]) -> Result<()> {
    for (index, step) in steps.iter().enumerate() {
        conditions::validate_step_condition(&step.condition)
            .with_context(|| format!("step {} if", index + 1))?;
    }
    Ok(())
}

pub(super) fn string_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn string_values<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Values, D::Error> {
    Ok(
        Option::<BTreeMap<String, Option<String>>>::deserialize(deserializer)?
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value)| (key, value.unwrap_or_default()))
            .collect(),
    )
}

fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn bool_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    match value.as_deref() {
        Some("true" | "True" | "TRUE" | "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON") => {
            Ok(true)
        }
        None
        | Some(
            "false" | "False" | "FALSE" | "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF",
        ) => Ok(false),
        _ => Err(D::Error::custom("expected a YAML boolean")),
    }
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}
