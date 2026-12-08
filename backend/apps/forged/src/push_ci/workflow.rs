use std::collections::BTreeMap;

use forged_runner::{
    MAX_WORKFLOW_JOBS, RunnerSelector, ServiceLevel, WorkflowDefinition, WorkflowYaml,
    is_builtin_action,
};
use forged_store::{
    PendingPushJob, RunnerJobGate, RunnerPipelinePlan, RunnerRouting, normalize_runner_label,
};
use serde_yaml::Value;

use super::{MergeQueueWorkflow, MergeQueueWorkflowPlan};

const MAX_JOB_BYTES: usize = 16 * 1024;
const MAX_PLANNED_JOBS: usize = 4096;
const MAX_PLANNED_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILTER_WORK: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) struct PlanBudget {
    jobs: usize,
    bytes: usize,
    filter_work: usize,
}

impl Default for PlanBudget {
    fn default() -> Self {
        Self {
            jobs: MAX_PLANNED_JOBS,
            bytes: MAX_PLANNED_BYTES,
            filter_work: MAX_FILTER_WORK,
        }
    }
}

impl PlanBudget {
    pub(super) fn record_filter_work(&mut self, work: usize) -> Option<()> {
        self.filter_work = self.filter_work.checked_sub(work)?;
        Some(())
    }

    fn record_job(&mut self, bytes: usize) -> Option<()> {
        if bytes > MAX_JOB_BYTES {
            return None;
        }
        self.jobs = self.jobs.checked_sub(1)?;
        self.bytes = self.bytes.checked_sub(bytes)?;
        Some(())
    }
}

pub(super) struct Workflow {
    definition: WorkflowDefinition,
    gates: BTreeMap<String, RunnerJobGate>,
    service_levels: BTreeMap<String, Option<ServiceLevel>>,
}

impl Workflow {
    pub(super) fn merge_queue_plan(&self, from_fork: bool) -> MergeQueueWorkflow {
        let Some(jobs) = self.plan_jobs(&mut PlanBudget::default()) else {
            return MergeQueueWorkflow::Invalid(
                "invalid job configuration or expanded job limit exceeded",
            );
        };
        if from_fork
            && jobs
                .iter()
                .any(|job| !RunnerRouting::self_hosted(&job.labels))
        {
            return MergeQueueWorkflow::Invalid(
                "fork merge queue validation requires self-hosted runners for every job",
            );
        }
        for job in self.definition.jobs.values() {
            if !job.environment.is_null() || job.manual() {
                return MergeQueueWorkflow::Invalid(
                    "merge queue validation jobs must be automatic and have no deployment environment",
                );
            }
            if job
                .steps
                .iter()
                .any(|step| !step.uses.is_empty() && !is_builtin_action(&step.uses))
            {
                return MergeQueueWorkflow::Invalid(
                    "merge queue validation uses an unsupported action",
                );
            }
        }
        if self
            .service_levels
            .values()
            .any(|level| *level == Some(ServiceLevel::HostPorts))
        {
            return MergeQueueWorkflow::Invalid(
                "merge queue validation cannot publish service ports",
            );
        }
        if self.service_levels.values().any(Option::is_none) {
            return MergeQueueWorkflow::Invalid(
                "merge queue validation uses unsupported service options or port mappings",
            );
        }
        MergeQueueWorkflow::Supported(MergeQueueWorkflowPlan {
            names: self.definition.jobs.keys().cloned().collect(),
            jobs,
        })
    }

    pub(super) fn parse(data: &[u8]) -> Option<Self> {
        let yaml = WorkflowYaml::parse(data).ok()?;
        Self::from_yaml(&yaml)
    }

    pub(super) fn from_yaml(yaml: &WorkflowYaml<'_>) -> Option<Self> {
        if !yaml.planning_values_supported() {
            return None;
        }
        let definition = WorkflowDefinition::decode(yaml).ok()?;
        if !definition.supports_planning() {
            return None;
        }
        let gates = definition
            .jobs
            .iter()
            .map(|(name, job)| {
                // The scheduler reads the expanded job name and CSV dependency
                // list. Only accept keys that survive both representations.
                if name.trim() != name
                    || name.is_empty()
                    || name.contains(',')
                    || name.contains(" (")
                {
                    return None;
                }
                let environment = match &job.environment {
                    Value::Null => None,
                    Value::String(_) => Some(yaml_string(&job.environment)?),
                    Value::Mapping(values) => Some(yaml_string(values.get("name")?)?),
                    _ => return None,
                }
                .filter(|name| !name.is_empty());
                if environment.is_some_and(|name| name.contains('\0')) {
                    return None;
                }
                Some((
                    name.clone(),
                    RunnerJobGate {
                        manual: job.manual(),
                        environment: environment.map(str::to_owned),
                    },
                ))
            })
            .collect::<Option<_>>()?;
        let service_levels = definition
            .jobs
            .iter()
            .map(|(name, job)| (name.clone(), job.service_level().ok()))
            .collect();
        Some(Self {
            definition,
            gates,
            service_levels,
        })
    }

    pub(super) fn schedule_catch_up(&self) -> bool {
        self.definition.schedule_catch_up
    }

    pub(super) fn runner_plan(
        self,
        routing: RunnerRouting,
        merge_queue: bool,
        stored: &[PendingPushJob],
    ) -> Option<RunnerPipelinePlan> {
        let verify = |rust_key_format| {
            let jobs = self.plan_jobs_with_keys(
                &mut PlanBudget::default(),
                Some(stored),
                rust_key_format,
            )?;
            if jobs.len() != stored.len() {
                return None;
            }
            for (job, saved) in jobs.iter().zip(stored) {
                let self_hosted = RunnerRouting::self_hosted(&job.labels);
                if !routing.accepts_all_jobs() && !self_hosted {
                    return None;
                }
                if merge_queue {
                    let base = job
                        .name
                        .split_once(" (")
                        .map_or(job.name.as_str(), |(base, _)| base);
                    let level = self.service_levels.get(base).copied().flatten()?;
                    if level == ServiceLevel::HostPorts {
                        return None;
                    }
                }
                if !job.matches_stored(saved) {
                    return None;
                }
            }
            Some(jobs)
        };
        let jobs = verify(false).or_else(|| verify(true))?;
        Some(RunnerPipelinePlan {
            jobs,
            gates: self.gates,
            routing,
        })
    }

    pub(super) fn plan_jobs(&self, budget: &mut PlanBudget) -> Option<Vec<PendingPushJob>> {
        self.plan_jobs_with_keys(budget, None, false)
    }

    fn plan_jobs_with_keys(
        &self,
        budget: &mut PlanBudget,
        stored: Option<&[PendingPushJob]>,
        rust_key_format: bool,
    ) -> Option<Vec<PendingPushJob>> {
        let mut jobs = Vec::new();
        for (name, job) in &self.definition.jobs {
            if name.contains('\0') {
                return None;
            }
            let runner_service_level = self
                .service_levels
                .get(name)
                .copied()
                .flatten()
                .unwrap_or(ServiceLevel::Basic) as i32;

            let needs = match &job.needs {
                Value::Null => Vec::new(),
                Value::String(value) if value.is_empty() => Vec::new(),
                Value::String(_) => vec![yaml_string(&job.needs)?],
                Value::Sequence(values) => values.iter().map(yaml_string).collect::<Option<_>>()?,
                _ => return None,
            };
            let need_csv = needs.join(",");

            let (runs_on, labels) = match job.runs_on.as_ref()? {
                RunnerSelector::Default => (None, Vec::new()),
                RunnerSelector::Name(value) => (
                    Some(value.as_str()),
                    normalized_labels(value.split([',', ' '])),
                ),
                RunnerSelector::Labels(values) => {
                    (None, normalized_labels(values.iter().map(String::as_str)))
                }
            };
            let default_image = runs_on
                .or_else(|| labels.first().map(String::as_str))
                .unwrap_or_default();
            let labels = labels.join(",");
            let remaining = (MAX_WORKFLOW_JOBS - jobs.len()).min(budget.jobs);
            let matrix = if rust_key_format {
                job.rust_matrix(remaining).ok()?
            } else {
                job.plan_matrix(remaining).ok()?
            };
            for index in 0..matrix.variants() {
                let (matrix_key, values) = if let Some(stored) = stored {
                    let key = &stored.get(jobs.len())?.matrix_key;
                    (key.clone(), matrix.matching_values(index, key)?)
                } else {
                    (matrix.key(index)?, matrix.values(index).collect())
                };
                let mut image = substitute_matrix(&job.image, values.iter().copied())?;
                if image.is_empty() {
                    let runs_on = substitute_matrix(default_image, values.iter().copied())?;
                    image = match runs_on.as_str() {
                        "ubuntu-latest" | "ubuntu-22.04" | "ubuntu-24.04" => {
                            "ubuntu:24.04".to_owned()
                        }
                        "" | "alpine-latest" | "alpine" => "alpine:3.24".to_owned(),
                        _ => runs_on,
                    };
                }
                if [name.as_str(), &image, &need_csv, &matrix_key, &labels]
                    .iter()
                    .any(|text| text.contains('\0'))
                {
                    return None;
                }
                let name_bytes = if matrix_key.is_empty() {
                    name.len()
                } else {
                    name.len() + matrix_key.len() + 3
                };
                budget.record_job(
                    name_bytes + image.len() + need_csv.len() + matrix_key.len() + labels.len(),
                )?;
                let name = if matrix_key.is_empty() {
                    name.clone()
                } else {
                    format!("{name} ({matrix_key})")
                };
                jobs.push(PendingPushJob {
                    name,
                    image,
                    needs: need_csv.clone(),
                    matrix_key,
                    labels: labels.clone(),
                    runner_service_level,
                });
            }
        }
        Some(jobs)
    }
}

pub(super) fn yaml_string(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    // Reject untyped strings that resemble timestamps, 0-prefixed octal,
    // or underscore-grouped numbers so scalar resolution stays unambiguous.
    let date_like = unsigned
        .as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix[4] == b'-' && prefix[..4].iter().all(u8::is_ascii_digit));
    let leading_zero = unsigned.len() > 1
        && unsigned.starts_with('0')
        && unsigned.bytes().all(|byte| byte.is_ascii_digit());
    let uppercase_radix =
        unsigned.starts_with("0X") || unsigned.starts_with("0O") || unsigned.starts_with("0B");
    let grouped_number = unsigned.starts_with(|ch: char| ch.is_ascii_digit() || ch == '.')
        && unsigned.contains('_')
        && unsigned.bytes().all(|byte| {
            byte.is_ascii_hexdigit() || matches!(byte, b'_' | b'.' | b'+' | b'-' | b'x' | b'o')
        });
    (!date_like && !leading_zero && !uppercase_radix && !grouped_number).then_some(text)
}

fn normalized_labels<'a>(values: impl Iterator<Item = &'a str>) -> Vec<String> {
    values
        .map(normalize_runner_label)
        .filter(|value| !value.is_empty())
        .collect()
}

fn substitute_matrix<'a>(
    text: &str,
    variables: impl Iterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    if text.len() > MAX_JOB_BYTES {
        return None;
    }
    let mut result = text.to_owned();
    for (name, value) in variables {
        for placeholder in [
            format!("${{{{ matrix.{name} }}}}"),
            format!("${{{{matrix.{name}}}}}"),
        ] {
            let matches = result.matches(&placeholder).count();
            if matches == 0 {
                continue;
            }
            let growth = value.len().saturating_sub(placeholder.len());
            if result.len() + matches * growth > MAX_JOB_BYTES {
                return None;
            }
            result = result.replace(&placeholder, value);
        }
    }
    Some(result)
}
