mod filters;
mod glob;
mod paths;
mod scheduled;
mod source;
mod workflow;

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use forged_git::{ReadRepository, ReceiveUpdate};
use forged_runner::WorkflowYaml;
use forged_store::{
    PendingPushJob, PendingPushWorkflow, PushWorkflowEvent, PushWorkflowTrigger,
    RunnerDispatchCandidate, RunnerPipelinePlan, RunnerRouting, Store, WorkflowPlan,
};
use serde_yaml::Value;
use tokio::sync::{OnceCell, Semaphore};

use filters::TriggerMatch;
use source::{
    ExactWorkflowSource, WorkflowDiscovery, WorkflowSources, discover_workflow_files,
    exact_workflow_source, read_bounded, workflow_path,
};
use workflow::{PlanBudget, Workflow};

pub(crate) use scheduled::{ScheduledWorkflow, scheduled_workflow_files};

static WORKFLOW_PLANNERS: Semaphore = Semaphore::const_new(2);

pub struct PullRequestSync<'a> {
    pub repo_id: i64,
    pub event_id: &'a str,
    pub reference: &'a str,
    pub head: &'a str,
    pub target: &'a str,
    pub target_tip: &'a str,
}

#[derive(Clone)]
enum WorkflowSelection {
    Push {
        reference: Arc<str>,
        before: Arc<str>,
    },
    Manual,
    PullRequest {
        action: &'static str,
        target: Arc<str>,
        target_tip: Arc<str>,
    },
}

impl WorkflowSelection {
    fn matches(
        &self,
        triggers: filters::Triggers<'_>,
        paths: Option<&[u8]>,
        budget: &mut PlanBudget,
    ) -> Option<TriggerMatch> {
        match self {
            Self::Push { reference, .. } => triggers.matches_push(reference, paths, budget),
            Self::Manual => triggers.matches_manual().map(TriggerMatch::from),
            Self::PullRequest { action, target, .. } => {
                triggers.matches_pull_request(action, target, paths, budget)
            }
        }
    }

    async fn changed_paths(&self, repo: &ReadRepository, commit: &str) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Push { before, .. } => paths::push_paths(repo, before, commit).await,
            Self::PullRequest { target_tip, .. } => {
                paths::pull_request_paths(repo, target_tip, commit).await
            }
            Self::Manual => anyhow::bail!("path comparison requires a Git ref event"),
        }
    }
}

pub async fn queue_push(
    store: &Store,
    repo: &ReadRepository,
    repo_id: i64,
    event_id: &str,
    update: &ReceiveUpdate,
) -> Result<()> {
    let reference = &update.name;
    let oid = &update.after;
    ensure!(object_id(oid), "invalid push object ID");
    if oid.bytes().all(|byte| byte == b'0') {
        return Ok(());
    }

    // Resolve workflows from the recorded object, bypassing replacement refs.
    let is_tag = reference.starts_with("refs/tags/");
    let is_branch = reference.starts_with("refs/heads/");
    let Some(commit) = repo.resolve_commit(oid).await? else {
        if !is_branch {
            return Ok(());
        }
        anyhow::bail!("journaled branch commit could not be resolved; retry push effects");
    };
    if !is_tag && !oid.eq_ignore_ascii_case(&commit) {
        if !is_branch {
            return Ok(());
        }
        anyhow::bail!("journaled branch commit could not be resolved; retry push effects");
    }
    let event = PushWorkflowEvent {
        repo_id,
        id: event_id,
        reference,
        commit: &commit,
        trigger: PushWorkflowTrigger::Push,
    };
    queue_workflows(
        store,
        repo,
        event,
        WorkflowSelection::Push {
            reference: reference.as_str().into(),
            before: update.before.as_str().into(),
        },
    )
    .await
}

pub async fn queue_pr_synchronize(
    store: &Store,
    repo: &ReadRepository,
    event: PullRequestSync<'_>,
) -> Result<()> {
    let Some(source) = event.reference.strip_prefix("refs/heads/") else {
        return Ok(());
    };
    if source.starts_with("refs/forks/") {
        return Ok(());
    }
    ensure!(object_id(event.head), "invalid pull request head object ID");
    let commit = repo
        .resolve_commit(event.head)
        .await?
        .filter(|commit| event.head.eq_ignore_ascii_case(commit))
        .context("journaled pull request commit could not be resolved; retry push effects")?;
    let queued = PushWorkflowEvent {
        repo_id: event.repo_id,
        id: event.event_id,
        reference: event.reference,
        commit: &commit,
        trigger: PushWorkflowTrigger::PullRequest {
            source,
            target_scope: event.target,
        },
    };
    let selection = WorkflowSelection::PullRequest {
        action: "synchronize",
        target: event.target.into(),
        target_tip: event.target_tip.into(),
    };
    queue_workflows(store, repo, queued, selection).await
}

pub(crate) async fn plan_pull_request_lifecycle(
    repo: &ReadRepository,
    head: &str,
    target: &str,
    target_tip: &str,
    action: &'static str,
) -> Result<Vec<PendingPushWorkflow>> {
    ensure!(object_id(head), "invalid pull request head object ID");
    plan_interactive_workflows(
        repo,
        head,
        WorkflowSelection::PullRequest {
            action,
            target: target.into(),
            target_tip: target_tip.into(),
        },
    )
    .await
}

async fn queue_workflows(
    store: &Store,
    repo: &ReadRepository,
    event: PushWorkflowEvent<'_>,
    selection: WorkflowSelection,
) -> Result<()> {
    let workflows = plan_interactive_workflows(repo, event.commit, selection).await?;
    store.queue_push_workflows(event, &workflows).await?;
    Ok(())
}

pub(crate) async fn plan_manual_dispatch(
    repo: &ReadRepository,
    commit: &str,
) -> Result<Vec<PendingPushWorkflow>> {
    plan_interactive_workflows(repo, commit, WorkflowSelection::Manual).await
}

async fn plan_interactive_workflows(
    repo: &ReadRepository,
    commit: &str,
    selection: WorkflowSelection,
) -> Result<Vec<PendingPushWorkflow>> {
    let sources = discover_workflow_files(repo, commit, WorkflowDiscovery::ReportFailures).await?;
    plan_workflow_files(repo, commit, sources, selection).await
}

enum FilePlan {
    Skip,
    NeedsPaths,
    Jobs(Vec<PendingPushJob>),
    Invalid(&'static str),
}

async fn plan_workflow_files(
    repo: &ReadRepository,
    commit: &str,
    sources: WorkflowSources,
    selection: WorkflowSelection,
) -> Result<Vec<PendingPushWorkflow>> {
    let mut workflows = Vec::new();
    let mut budget = PlanBudget::default();
    let changed_paths = OnceCell::<Option<Arc<Vec<u8>>>>::new();
    for (path, reason) in sources.invalid {
        workflows.push(PendingPushWorkflow {
            path,
            plan: WorkflowPlan::Invalid(reason),
        });
    }
    for file in sources.files {
        let Some(data) = read_bounded(
            repo,
            &["cat-file", "blob", &file.object],
            file.size,
            "read workflow",
        )
        .await
        .with_context(|| format!("read workflow {}", file.path))?
        else {
            workflows.push(PendingPushWorkflow {
                path: file.path,
                plan: WorkflowPlan::Invalid("The workflow file exceeds its input limit."),
            });
            continue;
        };
        let data = Arc::new(data);
        let cached = changed_paths.get().and_then(Option::as_ref).cloned();
        let (mut plan, mut remaining) =
            plan_file(data.clone(), selection.clone(), cached, budget).await?;
        if matches!(plan, FilePlan::NeedsPaths) {
            let loaded = changed_paths
                .get_or_try_init(|| async {
                    Ok::<_, anyhow::Error>(
                        selection.changed_paths(repo, commit).await?.map(Arc::new),
                    )
                })
                .await?;
            if let Some(paths) = loaded {
                (plan, remaining) =
                    plan_file(data, selection.clone(), Some(paths.clone()), remaining).await?;
            }
        }
        budget = remaining;
        let plan = match plan {
            FilePlan::Skip => continue,
            FilePlan::Jobs(jobs) => WorkflowPlan::Jobs(jobs),
            FilePlan::NeedsPaths => {
                WorkflowPlan::Invalid("The changed paths exceed the workflow filter limit.")
            }
            FilePlan::Invalid(reason) => WorkflowPlan::Invalid(reason),
        };
        workflows.push(PendingPushWorkflow {
            path: file.path,
            plan,
        });
    }
    Ok(workflows)
}

async fn plan_file(
    data: Arc<Vec<u8>>,
    selection: WorkflowSelection,
    paths: Option<Arc<Vec<u8>>>,
    mut budget: PlanBudget,
) -> Result<(FilePlan, PlanBudget)> {
    let permit = WORKFLOW_PLANNERS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let plan = (|| -> Result<FilePlan, &'static str> {
            let yaml = WorkflowYaml::parse(&data)
                .map_err(|_| "Invalid workflow YAML or YAML expansion limit exceeded.")?;
            if !yaml.trigger_values_supported() {
                return Err("Workflow trigger values are not supported.");
            }
            let triggers = filters::Triggers(yaml.document().get("on").unwrap_or(&Value::Null));
            Ok(
                match selection
                    .matches(triggers, paths.as_deref().map(Vec::as_slice), &mut budget)
                    .ok_or("Unsupported workflow filter or filter limit exceeded.")?
                {
                    TriggerMatch::Skip => FilePlan::Skip,
                    TriggerMatch::NeedsPaths => FilePlan::NeedsPaths,
                    TriggerMatch::Run => {
                        let workflow = Workflow::from_yaml(&yaml)
                            .ok_or("Invalid workflow jobs or unsupported workflow fields.")?;
                        let mut job_budget = budget;
                        let jobs = workflow
                            .plan_jobs(&mut job_budget)
                            .ok_or("Invalid job configuration or expanded job limit exceeded.")?;
                        budget = job_budget;
                        FilePlan::Jobs(jobs)
                    }
                },
            )
        })();
        (plan.unwrap_or_else(FilePlan::Invalid), budget)
    })
    .await
    .context("join workflow planner")
}

pub(crate) enum RetryWorkflowPlan {
    Missing,
    Invalid,
    Ready(Vec<PendingPushJob>),
}

pub(crate) async fn plan_workflow_retry(
    repo: &ReadRepository,
    commit: &str,
    path: &str,
) -> Result<RetryWorkflowPlan> {
    if !object_id(commit) || !workflow_path(path) {
        return Ok(RetryWorkflowPlan::Invalid);
    }
    if !repo
        .resolve_commit(commit)
        .await?
        .is_some_and(|resolved| resolved.eq_ignore_ascii_case(commit))
    {
        return Ok(RetryWorkflowPlan::Missing);
    }
    let data = match exact_workflow_source(repo, commit, path).await? {
        ExactWorkflowSource::Missing => return Ok(RetryWorkflowPlan::Missing),
        ExactWorkflowSource::Invalid => return Ok(RetryWorkflowPlan::Invalid),
        ExactWorkflowSource::Source(data) => data,
    };
    let permit = WORKFLOW_PLANNERS.acquire().await?;
    let jobs = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Workflow::parse(&data)?.plan_jobs(&mut PlanBudget::default())
    })
    .await
    .context("join retry workflow planner")?;
    Ok(jobs.map_or(RetryWorkflowPlan::Invalid, RetryWorkflowPlan::Ready))
}

pub(crate) async fn plan_runner_pipeline(
    repo: &ReadRepository,
    pipeline: &RunnerDispatchCandidate,
    routing: RunnerRouting,
    stored: Vec<PendingPushJob>,
) -> Result<Option<RunnerPipelinePlan>> {
    let path = pipeline.workflow.as_str();
    let commit = pipeline.commit_sha.as_str();
    let pinned = pipeline.workflow_sha.as_str();
    if !object_id(commit)
        || (pipeline.trigger == "merge_queue") == pinned.is_empty()
        || (!pinned.is_empty() && (pinned.len() != commit.len() || !object_id(pinned)))
        || !workflow_path(path)
    {
        return Ok(None);
    }
    if !repo
        .resolve_commit(commit)
        .await?
        .is_some_and(|resolved| resolved.eq_ignore_ascii_case(commit))
    {
        return Ok(None);
    }
    let workflow_commit = if pinned.is_empty() {
        commit
    } else {
        if !repo
            .resolve_commit(pinned)
            .await?
            .is_some_and(|resolved| resolved.eq_ignore_ascii_case(pinned))
        {
            return Ok(None);
        }
        pinned
    };
    let ExactWorkflowSource::Source(data) =
        exact_workflow_source(repo, workflow_commit, path).await?
    else {
        return Ok(None);
    };
    let merge_queue = pipeline.trigger == "merge_queue";
    let permit = WORKFLOW_PLANNERS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Workflow::parse(&data)?.runner_plan(routing, merge_queue, &stored)
    })
    .await
    .context("join Runner workflow planner")
}

/// Read the configured workflow from the exact target commit.
pub(crate) async fn validate_merge_queue_workflow(
    repo: &ReadRepository,
    base: &str,
    path: &str,
    from_fork: bool,
) -> Result<Option<Vec<String>>> {
    Ok(
        match plan_merge_queue_workflow(repo, base, path, from_fork).await? {
            MergeQueueWorkflow::Supported(plan) => Some(plan.names),
            MergeQueueWorkflow::Missing | MergeQueueWorkflow::Invalid(_) => None,
        },
    )
}

pub(crate) enum MergeQueueWorkflow {
    Supported(MergeQueueWorkflowPlan),
    Missing,
    Invalid(&'static str),
}

pub(crate) struct MergeQueueWorkflowPlan {
    pub names: Vec<String>,
    pub jobs: Vec<PendingPushJob>,
}

pub(crate) async fn plan_merge_queue_workflow(
    repo: &ReadRepository,
    base: &str,
    path: &str,
    from_fork: bool,
) -> Result<MergeQueueWorkflow> {
    if !object_id(base)
        || !workflow_path(path)
        || !(path.ends_with(".yml") || path.ends_with(".yaml"))
    {
        return Ok(MergeQueueWorkflow::Missing);
    }
    let data = match exact_workflow_source(repo, base, path).await? {
        ExactWorkflowSource::Source(data) => data,
        ExactWorkflowSource::Missing => return Ok(MergeQueueWorkflow::Missing),
        ExactWorkflowSource::Invalid => {
            return Ok(MergeQueueWorkflow::Invalid(
                "the configured validation workflow must be a regular file within the size limit",
            ));
        }
    };
    let permit = WORKFLOW_PLANNERS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Workflow::parse(&data).map_or(
            MergeQueueWorkflow::Invalid(
                "the configured validation workflow cannot be planned by Forge",
            ),
            |workflow| workflow.merge_queue_plan(from_fork),
        )
    })
    .await
    .context("join merge queue workflow validation")
}

pub(crate) fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
