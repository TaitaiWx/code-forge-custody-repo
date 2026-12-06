use std::borrow::Cow;

use anyhow::{Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::{
    Pool, Store,
    lfs_write::{UploadTransaction, storage_query},
};

pub struct PendingPushWorkflow {
    pub path: String,
    pub plan: WorkflowPlan,
}

pub enum WorkflowPlan {
    Jobs(Vec<PendingPushJob>),
    Invalid(&'static str),
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct PendingPushJob {
    pub name: String,
    pub image: String,
    pub needs: String,
    pub matrix_key: String,
    pub labels: String,
    /// 0 is basic, 1 adds health options, 2 adds the health start interval, and 3 adds host ports.
    pub runner_service_level: i32,
}

impl PendingPushJob {
    pub fn matches_stored(&self, stored: &Self) -> bool {
        self.name == stored.name
            && self.image == stored.image
            && self.needs == stored.needs
            && self.matrix_key == stored.matrix_key
            && self.labels == stored.labels
            // Older rows and jobs dispatched to the host shell use level zero.
            && (stored.runner_service_level == 0
                || stored.runner_service_level == self.runner_service_level)
    }
}

pub struct PushWorkflowEvent<'a> {
    pub repo_id: i64,
    pub id: &'a str,
    pub reference: &'a str,
    pub commit: &'a str,
    pub trigger: PushWorkflowTrigger<'a>,
}

pub enum PushWorkflowTrigger<'a> {
    Push,
    PullRequest {
        source: &'a str,
        target_scope: &'a str,
    },
}

pub(crate) fn pipeline_branch_reference(branch: &str) -> Cow<'_, str> {
    // An existing branch name may itself begin with `refs/`. Give Runner
    // clients its complete heads ref so they can distinguish it from a tag.
    if branch.starts_with("refs/") {
        Cow::Owned(format!("refs/heads/{branch}"))
    } else {
        Cow::Borrowed(branch)
    }
}

pub(crate) struct QueuePipeline<'a> {
    pub(crate) repo_id: i64,
    pub(crate) commit: &'a str,
    pub(crate) reference: &'a str,
    pub(crate) path: &'a str,
    pub(crate) trigger: &'a str,
    pub(crate) timestamp: &'a str,
    pub(crate) event_key: Option<&'a str>,
    pub(crate) workflow_sha: &'a str,
}

pub(crate) async fn ensure_dispatch_workspace(
    tx: &mut UploadTransaction,
    repo_id: i64,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO ci_workspace_dispatch (workspace_id)
             SELECT workspace_id FROM repository_workspaces WHERE repo_id = $1
             ON CONFLICT(workspace_id) DO NOTHING"
        )
        .bind(repo_id),
        execute
    )
    .context("initialize CI workspace dispatch")
}

pub(crate) async fn queue_pipeline(
    tx: &mut UploadTransaction,
    pipeline: QueuePipeline<'_>,
    jobs: &[PendingPushJob],
) -> Result<Option<i64>> {
    let Some(pipeline_id) = create_pipeline(tx, &pipeline, false).await? else {
        return Ok(None);
    };
    for job in jobs {
        storage_query!(
            &mut *tx,
            sqlx::query(
                "INSERT INTO jobs (pipeline_id, name, image, needs, matrix_key, labels, runner_service_level)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)"
            )
            .bind(pipeline_id)
            .bind(&job.name)
            .bind(&job.image)
            .bind(&job.needs)
            .bind(&job.matrix_key)
            .bind(&job.labels)
            .bind(job.runner_service_level),
            execute
        )
        .with_context(|| format!("queue job {} for {}", job.name, pipeline.path))?;
    }
    Ok(Some(pipeline_id))
}

async fn create_pipeline(
    tx: &mut UploadTransaction,
    pipeline: &QueuePipeline<'_>,
    invalid: bool,
) -> Result<Option<i64>> {
    let pipeline_id: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "INSERT INTO pipelines
                 (repo_id, commit_sha, ref, workflow, status, trigger, created_at,
                  dispatch_ready, push_event_key, workflow_sha, finished_at)
             VALUES ($1, $2, $3, $4, $9, $5, $6, $10, $7, $8, $11)
             ON CONFLICT(push_event_key) DO NOTHING RETURNING id"
        )
        .bind(pipeline.repo_id)
        .bind(pipeline.commit)
        .bind(pipeline.reference)
        .bind(pipeline.path)
        .bind(pipeline.trigger)
        .bind(pipeline.timestamp)
        .bind(pipeline.event_key)
        .bind(pipeline.workflow_sha)
        .bind(if invalid { "failure" } else { "pending" })
        .bind(i32::from(!invalid))
        .bind(invalid.then_some(pipeline.timestamp)),
        fetch_optional
    )
    .with_context(|| format!("record workflow {}", pipeline.path))?;
    Ok(pipeline_id)
}

pub(crate) async fn record_workflow_plan(
    tx: &mut UploadTransaction,
    pipeline: QueuePipeline<'_>,
    plan: &WorkflowPlan,
) -> Result<Option<i64>> {
    let reason = match plan {
        WorkflowPlan::Jobs(jobs) => return queue_pipeline(tx, pipeline, jobs).await,
        WorkflowPlan::Invalid(reason) => *reason,
    };
    let Some(pipeline_id) = create_pipeline(tx, &pipeline, true).await? else {
        return Ok(None);
    };
    record_workflow_validation_job(tx, pipeline_id, pipeline.timestamp, reason).await?;
    Ok(Some(pipeline_id))
}

pub(crate) async fn record_workflow_validation_job(
    tx: &mut UploadTransaction,
    pipeline_id: i64,
    timestamp: &str,
    reason: &str,
) -> Result<()> {
    let job_id: i64 = storage_query!(
        &mut *tx,
        sqlx::query_scalar(
            "INSERT INTO jobs (pipeline_id, name, status, exit_code, finished_at)
             VALUES ($1, 'Workflow validation', 'failure', 1, $2) RETURNING id"
        )
        .bind(pipeline_id)
        .bind(timestamp),
        fetch_one
    )
    .context("record failed workflow validation")?;
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO job_logs (job_id, seq, timestamp, stream, line)
             VALUES ($1, 1, $2, 'system', $3)"
        )
        .bind(job_id)
        .bind(timestamp)
        .bind(reason),
        execute
    )
    .context("record workflow validation log")?;
    Ok(())
}

impl Store {
    /// Publish the workflows and their jobs to the existing CI dispatcher.
    /// The journal ref and event scope are also the Go dispatcher's deduplication key.
    pub async fn queue_push_workflows(
        &self,
        event: PushWorkflowEvent<'_>,
        workflows: &[PendingPushWorkflow],
    ) -> Result<()> {
        if workflows.is_empty() {
            return Ok(());
        }
        self.require_write_access()?;
        let (trigger, stored_ref, scope) = match event.trigger {
            PushWorkflowTrigger::Push => (
                "push",
                Cow::Borrowed(
                    event
                        .reference
                        .strip_prefix("refs/heads/")
                        .filter(|name| !name.starts_with("refs/"))
                        .unwrap_or(event.reference),
                ),
                None,
            ),
            PushWorkflowTrigger::PullRequest {
                source,
                target_scope,
            } => (
                "pull_request",
                pipeline_branch_reference(source),
                Some(target_scope),
            ),
        };
        let mut event_key = Sha256::new();
        event_key.update(event.id);
        event_key.update(b"\0");
        event_key.update(event.reference);
        event_key.update(b"\0");
        if let Some(scope) = scope {
            event_key.update(scope);
            event_key.update(b"\0");
        }
        event_key.update(trigger);
        event_key.update(b"\0");
        let now = Utc::now().format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string();

        // Both drivers use the same writes. Take the repository lock first,
        // matching repository moves and CI queue creation in Go.
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
            }
            Pool::Postgres(pool) => UploadTransaction::Postgres(pool.begin().await?),
        };
        let lock_repo = tx.locking_sql(
            "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' AND is_archived = 0",
            "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' AND is_archived = 0 FOR UPDATE",
        );
        let repository: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(lock_repo).bind(event.repo_id),
            fetch_optional
        )
        .context("lock repository for push pipelines")?;
        if repository.is_none() {
            return Ok(());
        }
        ensure_dispatch_workspace(&mut tx, event.repo_id).await?;
        for workflow in workflows {
            let key = hex::encode(event_key.clone().chain_update(&workflow.path).finalize());
            record_workflow_plan(
                &mut tx,
                QueuePipeline {
                    repo_id: event.repo_id,
                    commit: event.commit,
                    reference: &stored_ref,
                    path: &workflow.path,
                    trigger,
                    timestamp: &now,
                    event_key: Some(&key),
                    workflow_sha: "",
                },
                &workflow.plan,
            )
            .await?;
        }
        tx.commit().await.context("commit push workflows")
    }
}
