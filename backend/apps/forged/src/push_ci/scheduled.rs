use anyhow::{Context, Result};
use forged_git::ReadRepository;
use forged_runner::WorkflowYaml;
use forged_store::WorkflowPlan;
use yaml_serde::Value;

use super::{
    PlanBudget, WORKFLOW_PLANNERS, Workflow,
    source::{WorkflowDiscovery, WorkflowFile, discover_workflow_files, read_bounded},
};

pub(crate) struct ScheduledWorkflowSource(WorkflowFile);

pub(crate) struct ScheduledWorkflow {
    pub(crate) cron: Vec<String>,
    pub(crate) catch_up: bool,
    pub(crate) plan: WorkflowPlan,
}

pub(crate) async fn scheduled_workflow_files(
    repo: &ReadRepository,
    commit: &str,
) -> Result<Vec<ScheduledWorkflowSource>> {
    Ok(
        discover_workflow_files(repo, commit, WorkflowDiscovery::Scheduled)
            .await?
            .files
            .into_iter()
            .map(ScheduledWorkflowSource)
            .collect(),
    )
}

impl ScheduledWorkflowSource {
    pub(crate) fn path(&self) -> &str {
        &self.0.path
    }

    pub(crate) async fn plan(&self, repo: &ReadRepository) -> Result<Option<ScheduledWorkflow>> {
        let Some(data) = read_bounded(
            repo,
            &["cat-file", "blob", &self.0.object],
            self.0.size,
            "read scheduled workflow",
        )
        .await?
        else {
            return Ok(None);
        };
        let permit = WORKFLOW_PLANNERS.acquire().await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let yaml = WorkflowYaml::parse(&data).ok()?;
            let cron = match yaml.document().get("on")?.get("schedule")? {
                Value::Sequence(entries) => entries.iter().filter_map(cron_expression).collect(),
                entry => cron_expression(entry).into_iter().collect::<Vec<_>>(),
            };
            if cron.is_empty() {
                return None;
            }
            let planned = Workflow::from_yaml(&yaml).and_then(|workflow| {
                Some((
                    workflow.schedule_catch_up(),
                    workflow.plan_jobs(&mut PlanBudget::default())?,
                ))
            });
            let (catch_up, plan) = match planned {
                Some((catch_up, jobs)) => (catch_up, WorkflowPlan::Jobs(jobs)),
                None => (
                    false,
                    WorkflowPlan::Invalid("Invalid workflow jobs or expanded job limit exceeded."),
                ),
            };
            Some(ScheduledWorkflow {
                cron,
                catch_up,
                plan,
            })
        })
        .await
        .context("join scheduled workflow planner")
    }
}

fn cron_expression(entry: &Value) -> Option<String> {
    entry.get("cron")?.as_str().map(str::to_owned)
}
