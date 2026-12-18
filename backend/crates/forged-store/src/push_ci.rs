use std::borrow::Cow;

use anyhow::{Context, Result};
use jiff::Timestamp;
use sha2::{Digest, Sha256};

use crate::{
    Store,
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
             SELECT rw.workspace_id FROM repository_workspaces rw
             WHERE rw.repo_id = $1 AND NOT EXISTS (
                 SELECT 1 FROM ci_workspace_dispatch d WHERE d.workspace_id = rw.workspace_id
             )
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
    for batch in jobs.chunks(128) {
        macro_rules! insert {
            ($db:expr) => {{
                let mut query = sqlx::QueryBuilder::new(
                    "INSERT INTO jobs (pipeline_id, name, image, needs, matrix_key, labels, runner_service_level) "
                );
                query.push_values(batch, |mut row, job| {
                    row.push_bind(pipeline_id)
                        .push_bind(&job.name)
                        .push_bind(&job.image)
                        .push_bind(&job.needs)
                        .push_bind(&job.matrix_key)
                        .push_bind(&job.labels)
                        .push_bind(job.runner_service_level);
                });
                query.build().execute(&mut **$db).await.map(|_| ())
            }};
        }
        match tx {
            UploadTransaction::Sqlite(db) => insert!(db),
            UploadTransaction::Postgres(db) => insert!(db),
        }
        .with_context(|| format!("queue jobs for {}", pipeline.path))?;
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
    /// Publish the workflows and their jobs to the CI dispatcher, using the
    /// journal ref and event scope as the deduplication key.
    pub async fn queue_push_workflows(
        &self,
        event: PushWorkflowEvent<'_>,
        workflows: &[PendingPushWorkflow],
    ) -> Result<()> {
        if workflows.is_empty() {
            return Ok(());
        }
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
        let timing = forged_concurrency::CiTiming::capture();
        let now = format!("{:.9}", Timestamp::now());

        let mut tx = self.begin_storage_transaction().await?;
        let lock_repo = tx.locking_sql(
            "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' AND is_archived = 0",
            "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' AND is_archived = 0 FOR SHARE",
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
        let mut pending = Vec::new();
        for workflow in workflows {
            let key = hex::encode(event_key.clone().chain_update(&workflow.path).finalize());
            let created = record_workflow_plan(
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
            if let Some(id) = created
                && matches!(workflow.plan, WorkflowPlan::Jobs(_))
            {
                pending.push(id);
            }
        }
        tx.commit().await.context("commit push workflows")?;
        if !pending.is_empty() {
            for id in pending {
                timing.record("created", id);
            }
            self.runner_dispatch.notify_one();
        }
        Ok(())
    }
}
