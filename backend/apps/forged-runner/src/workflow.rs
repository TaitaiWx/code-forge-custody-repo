mod definition;
mod matrix;
mod yaml;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::Deserialize;

use crate::actions::{is_cache, translate};
use crate::client::{Job, Values};
use crate::conditions;

pub use definition::{MAX_WORKFLOW_JOBS, RunnerSelector, Service, Step, WorkflowDefinition};
use definition::{string_value, validate_step_conditions};
pub use matrix::Matrix;
pub use yaml::WorkflowYaml;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Composite {
    inputs: BTreeMap<String, Input>,
    steps: Vec<Step>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Input {
    #[serde(deserialize_with = "string_value")]
    default: String,
}

pub struct Plan {
    pub lfs: Option<globset::GlobSet>,
    pub env: Values,
    pub matrix: Values,
    pub steps: Vec<Step>,
    pub conditions: Vec<String>,
    pub services: BTreeMap<String, Service>,
    pub timeout: Duration,
}

pub fn load(workspace: &Path, job: &Job, alternate: Option<&[u8]>) -> Result<Plan> {
    let source;
    let data = match alternate {
        Some(data) => data,
        None => {
            ensure!(valid_relative(&job.workflow), "invalid workflow path");
            source = read_file(workspace, &job.workflow).context("read claimed workflow")?;
            &source
        }
    };
    let mut workflow = WorkflowDefinition::decode(&WorkflowYaml::parse(data)?)?;
    let suffix = format!(" ({})", job.matrix_key);
    let name = job.name.strip_suffix(&suffix).unwrap_or(&job.name);
    let spec = workflow
        .jobs
        .remove(name)
        .context("claimed job is missing from its workflow")?;
    let matrix = spec.matrix(&job.matrix_key)?;
    workflow.env.extend(spec.env);
    let lfs = spec.lfs.patterns(&spec.steps)?;
    let (steps, conditions) = resolve_steps(workspace, spec.steps)?;
    let minutes = if spec.timeout_minutes <= 0 {
        60
    } else {
        spec.timeout_minutes.min(24 * 60)
    };
    Ok(Plan {
        lfs,
        env: workflow.env,
        matrix,
        services: spec.services,
        steps,
        conditions,
        timeout: Duration::from_secs(minutes as u64 * 60),
    })
}

fn resolve_steps(workspace: &Path, input: Vec<Step>) -> Result<(Vec<Step>, Vec<String>)> {
    let mut steps = Vec::new();
    let mut groups = Vec::new();
    for mut step in input {
        ensure!(
            step.has_action(),
            "step {:?} must specify exactly one of run or uses",
            step.name
        );
        if step.uses.is_empty() || is_cache(&step.uses) || crate::actions::uses_workspace(&step) {
            steps.push(step);
            continue;
        }
        if let Some(script) = translate(&step.uses, &step.with) {
            step.run = script;
            if step.name.is_empty() {
                step.name = format!("uses: {}", step.uses);
            }
            steps.push(step);
            continue;
        }

        let relative = step
            .uses
            .strip_prefix("./")
            .filter(|path| valid_relative(path))
            .with_context(|| format!("unsupported step reference {:?}", step.uses))?;
        let data = read_file(workspace, relative).context("read composite step")?;
        let composite: Composite = WorkflowYaml::parse(&data)?.deserialize()?;
        ensure!(!composite.steps.is_empty(), "composite has no steps");
        validate_step_conditions(&composite.steps)?;
        let mut inputs = Values::new();
        for (key, input) in composite.inputs {
            let value = step.with.get(&key).cloned().unwrap_or(input.default);
            inputs.insert(key, value);
        }
        let group = (!step.condition.is_empty()).then(|| {
            groups.push(step.condition.clone());
            groups.len() - 1
        });
        for mut child in composite.steps {
            ensure!(
                child.uses.is_empty() && !child.run.trim().is_empty(),
                "composite steps must specify run and cannot specify nested uses"
            );
            ensure!(
                group.is_none() || child.condition.is_empty(),
                "a conditional composite cannot also contain a conditional step"
            );
            child.name = substitute("inputs", &child.name, &inputs);
            child.run = substitute("inputs", &child.run, &inputs);
            let mut env = step.env.clone();
            env.extend(
                child
                    .env
                    .into_iter()
                    .map(|(key, value)| (key, substitute("inputs", &value, &inputs))),
            );
            child.env = env;
            child.condition_group = group;
            child.continue_on_error |= step.continue_on_error;
            steps.push(child);
        }
    }

    let mut declared = BTreeSet::new();
    for (index, step) in steps.iter().enumerate() {
        conditions::Context {
            declared_cache_hits: Some(&declared),
            ..Default::default()
        }
        .evaluate(
            step.condition_group
                .map_or(&step.condition, |group| &groups[group]),
        )
        .with_context(|| format!("step {} if", index + 1))?;
        if is_cache(&step.uses) && !step.id.is_empty() {
            declared.insert(cache_output(&step.id));
        }
    }
    Ok((steps, groups))
}

pub fn cache_output(id: &str) -> String {
    format!("steps.{id}.outputs.cache-hit")
}

pub fn git_context(job: &Job, repo: &str) -> Values {
    let reference = &job.git_ref;
    let full_ref = if reference.is_empty() || reference.starts_with("refs/") {
        reference.clone()
    } else {
        format!("refs/heads/{reference}")
    };
    let short_ref = reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/tags/"))
        .unwrap_or(reference);
    [
        ("event_name", job.trigger.clone()),
        ("ref", full_ref),
        ("ref_name", short_ref.to_owned()),
        ("sha", job.commit_sha.clone()),
        ("repository", repo.to_owned()),
        ("actor", "ci".into()),
        ("run_id", job.pipeline_id.to_string()),
        ("run_number", job.pipeline_id.to_string()),
        ("workflow", job.workflow.clone()),
        ("job", job.name.clone()),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), value))
    .collect()
}

pub fn substitute(namespace: &str, text: &str, values: &Values) -> String {
    static REFERENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$\{\{\s*([a-z]+)\.([^\s{}]+)\s*\}\}").unwrap());
    if !text.contains("${{") {
        return text.to_owned();
    }
    let mut result = String::with_capacity(text.len());
    let mut start = 0;
    for captures in REFERENCE.captures_iter(text) {
        if &captures[1] != namespace {
            continue;
        }
        let value = values.get(&captures[2]);
        if value.is_none() && namespace != "secrets" {
            continue;
        }
        let matched = captures.get(0).unwrap();
        result.push_str(&text[start..matched.start()]);
        result.push_str(value.map_or("", String::as_str));
        start = matched.end();
    }
    result.push_str(&text[start..]);
    result
}

pub fn valid_relative(path: &str) -> bool {
    !path.contains('\0') && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn read_file(workspace: &Path, name: &str) -> Result<Vec<u8>> {
    let workspace = workspace
        .canonicalize()
        .context("resolve workflow checkout")?;
    let target = workspace.join(name).canonicalize()?;
    ensure!(
        target.starts_with(&workspace) && target.metadata()?.is_file(),
        "workflow file must be a regular file within the checkout"
    );
    let mut body = Vec::new();
    fs::File::open(target)?
        .take(yaml::MAX_WORKFLOW_BYTES as u64 + 1)
        .read_to_end(&mut body)?;
    ensure!(
        body.len() <= yaml::MAX_WORKFLOW_BYTES,
        "workflow or composite exceeds the size limit"
    );
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::{Job, Values, load, substitute};

    #[test]
    fn resolves_missing_secrets_to_empty_without_recursing_into_values() {
        let secrets = Values::from([
            ("A".into(), "${{ secrets.B }}".into()),
            ("B".into(), "value".into()),
        ]);
        let text = "${{ secrets.A }}:${{secrets.B}}:${{ secrets.MISSING }}:${{ env.TARGET }}";
        assert_eq!(
            substitute("secrets", text, &secrets),
            "${{ secrets.B }}:value::${{ env.TARGET }}"
        );
    }

    #[test]
    fn prepares_claimed_matrix_job_and_rejects_invalid_paths_or_variants() -> anyhow::Result<()> {
        let workspace = tempfile::tempdir()?;
        std::fs::create_dir(workspace.path().join(".forge"))?;
        std::fs::write(
            workspace.path().join(".forge/workflow.yaml"),
            r#"
env:
  MODE: root
jobs:
  build:
    runs-on: [self-hosted, linux]
    env:
      MODE: job
    strategy:
      matrix:
        platform: [arm64, amd64]
    steps:
      - uses: actions/checkout@v4
      - run: echo ${{ matrix.platform }}
        env:
          MODE: step
"#,
        )?;
        let mut job = Job {
            name: "build (platform=arm64)".to_owned(),
            workflow: ".forge/workflow.yaml".to_owned(),
            matrix_key: "platform=arm64".to_owned(),
            ..Job::default()
        };
        let plan = load(workspace.path(), &job, None)?;
        assert_eq!(plan.steps.len(), 2);
        assert!(plan.steps[0].run.is_empty());
        assert!(crate::actions::uses_workspace(&plan.steps[0]));
        assert_eq!(plan.matrix["platform"], "arm64");
        assert_eq!(plan.env["MODE"], "job");
        assert_eq!(plan.steps[1].env["MODE"], "step");

        job.name = "build (platform=other)".to_owned();
        job.matrix_key = "platform=other".to_owned();
        assert!(load(workspace.path(), &job, None).is_err());
        job.name = "build (platform=arm64)".to_owned();
        job.matrix_key = "platform=arm64".to_owned();
        job.workflow = "../workflow.yaml".to_owned();
        let error = load(workspace.path(), &job, None)
            .err()
            .expect("relative path validation");
        assert_eq!(error.to_string(), "invalid workflow path");
        Ok(())
    }
}
