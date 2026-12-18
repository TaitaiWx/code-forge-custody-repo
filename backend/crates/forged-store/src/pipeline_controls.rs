use anyhow::Context;
use serde::Serialize;

use crate::{
    Identity, PendingPushJob, PendingPushWorkflow, ReadableRepository, Store, WorkflowPlan,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_ci::{QueuePipeline, ensure_dispatch_workspace, queue_pipeline, record_workflow_plan},
    repository_change::{ChangeGrant, ChangeScope, RepositoryLock},
    repository_tag_write::check_tag_write_access,
    webhooks::enqueue_webhooks_in_transaction,
};

const ACTIVE_PIPELINE: &str = "status IN ('pending', 'running', 'awaiting_approval')";
const MANUAL_TRIGGER_EVENT: &str = "ci.manual_triggered";

#[derive(Debug)]
pub enum PipelineControlError {
    RepositoryNotFound,
    RepositoryChanged,
    Forbidden,
    Maintenance(String),
    PipelineNotFound,
    PipelineChanged,
    EnvironmentBusy,
    DeploymentChanged,
    RedeployUnsupported,
    ProtectedTag,
    TagPolicyUnavailable(anyhow::Error),
    MergeQueueRetry,
    JobNotFound,
    JobNotManual,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for PipelineControlError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for PipelineControlError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct PipelineRetrySource {
    pub commit_sha: String,
    pub reference: String,
    pub workflow: String,
    pub workflow_sha: String,
    pub trigger: String,
}

#[derive(sqlx::FromRow)]
struct PipelineForControl {
    #[sqlx(flatten)]
    source: PipelineRetrySource,
    status: String,
}

impl UploadTransaction {
    pub(crate) async fn cancel_active_jobs(
        &mut self,
        pipeline_id: i64,
        ended_at: &str,
    ) -> Result<Vec<i64>, sqlx::Error> {
        storage_query!(
            self,
            sqlx::query_scalar(
                "UPDATE jobs SET status = 'canceled', finished_at = $2,
                        runner_token_hash = '', runner_lease_until = 0
                 WHERE pipeline_id = $1 AND status NOT IN ('success', 'failure', 'canceled')
                 RETURNING id"
            )
            .bind(pipeline_id)
            .bind(ended_at),
            fetch_all
        )
    }
}

impl crate::PendingReads {
    pub(crate) fn notify_canceled(&self, jobs: Vec<i64>) {
        for id in jobs {
            if let Some(waiters) = self.runner_leases.take(&id) {
                waiters.notify_waiters();
            }
        }
    }
}

impl Store {
    pub async fn cancel_repository_pipeline(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        pipeline_id: i64,
    ) -> Result<(), PipelineControlError> {
        let (mut tx, can_admin) = self.begin_pipeline_control(repository, actor).await?;
        load_control_pipeline(&mut tx, repository.id, pipeline_id, can_admin).await?;

        // Fence the dispatcher and runners before updating jobs. A finished
        // run keeps its recorded status, and repeated cancels are safe.
        let ended_at = now();
        let canceled: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "UPDATE pipelines SET status = 'canceled', finished_at = $3,
                        dispatch_ready = 0, dispatch_token = '', dispatch_until = 0
                 WHERE id = $1 AND repo_id = $2 AND {ACTIVE_PIPELINE} RETURNING id"
            )))
            .bind(pipeline_id)
            .bind(repository.id)
            .bind(&ended_at),
            fetch_optional
        )?;
        if canceled.is_none() {
            return Ok(());
        }
        let jobs = tx.cancel_active_jobs(pipeline_id, &ended_at).await?;
        crate::ci_deployments::fail_active_deployments(&mut tx, pipeline_id, &ended_at).await?;
        tx.commit().await?;
        self.pending_reads.notify_canceled(jobs);
        Ok(())
    }

    /// Resolve the original Git source before planning jobs outside the transaction.
    pub async fn pipeline_retry_source(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        pipeline_id: i64,
    ) -> Result<PipelineRetrySource, PipelineControlError> {
        let (mut tx, can_admin) = self.begin_pipeline_control(repository, actor).await?;
        let source = retry_source(&mut tx, repository.id, pipeline_id, can_admin).await?;
        tx.commit().await?;
        Ok(source)
    }

    pub async fn retry_repository_pipeline(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        pipeline_id: i64,
        expected: &PipelineRetrySource,
        jobs: &[PendingPushJob],
    ) -> Result<i64, PipelineControlError> {
        let (mut tx, can_admin) = self.begin_pipeline_control(repository, actor).await?;
        let current = retry_source(&mut tx, repository.id, pipeline_id, can_admin).await?;
        if current != *expected {
            return Err(PipelineControlError::PipelineChanged);
        }
        ensure_dispatch_workspace(&mut tx, repository.id).await?;
        let new_id = queue_pipeline(
            &mut tx,
            QueuePipeline {
                repo_id: repository.id,
                commit: &current.commit_sha,
                reference: &current.reference,
                path: &current.workflow,
                trigger: &current.trigger,
                timestamp: &now(),
                event_key: None,
                workflow_sha: &current.workflow_sha,
            },
            jobs,
        )
        .await?
        .context("retry did not create a pipeline")?;
        tx.commit().await?;
        self.runner_dispatch.notify_one();
        Ok(new_id)
    }

    /// Queue the dispatched workflows and return the last queued pipeline ID.
    pub async fn dispatch_repository_workflows(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        branch: &str,
        commit: &str,
        workflows: &[PendingPushWorkflow],
    ) -> Result<i64, PipelineControlError> {
        let (mut tx, _) = self.begin_pipeline_control(repository, actor).await?;
        ensure_dispatch_workspace(&mut tx, repository.id).await?;
        // Preserve the full Git namespace when the literal branch itself
        // starts with refs/, so it cannot be confused with a tag ref.
        let full_reference;
        let reference = if branch.starts_with("refs/") {
            full_reference = format!("refs/heads/{branch}");
            full_reference.as_str()
        } else {
            branch
        };
        let timestamp = now();
        let mut last = None;
        let mut last_runnable = None;
        for workflow in workflows {
            last = record_workflow_plan(
                &mut tx,
                QueuePipeline {
                    repo_id: repository.id,
                    commit,
                    reference,
                    path: &workflow.path,
                    trigger: "manual",
                    timestamp: &timestamp,
                    event_key: None,
                    workflow_sha: "",
                },
                &workflow.plan,
            )
            .await?;
            if matches!(workflow.plan, WorkflowPlan::Jobs(_)) {
                last_runnable = last;
            }
        }
        let pipeline_id = last_runnable
            .or(last)
            .context("dispatch did not create a pipeline")?;
        tx.commit().await?;
        self.runner_dispatch.notify_one();
        Ok(pipeline_id)
    }

    pub async fn trigger_repository_manual_job(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        pipeline_id: i64,
        job_id: i64,
    ) -> Result<(), PipelineControlError> {
        let (mut tx, can_admin) = self.begin_pipeline_control(repository, actor).await?;
        let pipeline =
            load_control_pipeline(&mut tx, repository.id, pipeline_id, can_admin).await?;
        let job: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT status FROM jobs WHERE pipeline_id = $1 AND id = $2")
                .bind(pipeline_id)
                .bind(job_id),
            fetch_optional
        )?;
        let status = job.ok_or(PipelineControlError::JobNotFound)?;
        if status != "manual_pending"
            || !matches!(
                pipeline.status.as_str(),
                "pending" | "running" | "awaiting_approval"
            )
        {
            return Err(PipelineControlError::JobNotManual);
        }

        // The scheduler rechecks dependencies and any environment approval on
        // the next dispatch. This transition only opens the manual gate.
        let claimed: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE jobs SET status = 'pending', manual_triggered = 1
                 WHERE pipeline_id = $1 AND id = $2 AND status = 'manual_pending' RETURNING id"
            )
            .bind(pipeline_id)
            .bind(job_id),
            fetch_optional
        )?;
        if claimed.is_none() {
            return Err(PipelineControlError::JobNotManual);
        }
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE pipelines SET dispatch_ready = 1
                 WHERE id = $1 AND repo_id = $2 AND {ACTIVE_PIPELINE}"
            )))
            .bind(pipeline_id)
            .bind(repository.id),
            execute
        )?;
        enqueue_manual_event(&mut tx, repository, actor, pipeline_id, job_id).await?;
        tx.commit().await?;
        self.runner_dispatch.notify_one();
        Ok(())
    }

    pub(crate) async fn begin_pipeline_control(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
    ) -> Result<(UploadTransaction, bool), PipelineControlError> {
        self.begin_repository_change(repository, actor, false, false)
            .await
    }

    pub(crate) async fn begin_reviewable_repository_change(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
    ) -> Result<(UploadTransaction, bool), PipelineControlError> {
        self.begin_repository_change(repository, actor, false, true)
            .await
    }

    pub(crate) async fn begin_repository_admin_change(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
    ) -> Result<UploadTransaction, PipelineControlError> {
        let (tx, admin) = self
            .begin_repository_change(repository, actor, true, false)
            .await?;
        if !admin {
            return Err(PipelineControlError::Forbidden);
        }
        Ok(tx)
    }

    pub(crate) async fn begin_repository_change(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        allow_archived: bool,
        snapshot: bool,
    ) -> Result<(UploadTransaction, bool), PipelineControlError> {
        self.begin_locked_change(
            repository,
            actor,
            allow_archived,
            snapshot,
            RepositoryLock::Exclusive,
        )
        .await
    }

    pub(crate) async fn begin_locked_change(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        allow_archived: bool,
        snapshot: bool,
        lock: RepositoryLock,
    ) -> Result<(UploadTransaction, bool), PipelineControlError> {
        let mut retries = 2;
        let (mut tx, scope) = loop {
            let mut tx = if snapshot {
                self.begin_authorization_snapshot().await
            } else {
                self.begin_storage_transaction().await
            }
            .context("begin repository change")?;
            if !snapshot {
                tx.lock_repository(repository.id, lock).await?;
            }
            match tx
                .change_scope(repository.id, actor, snapshot.then_some(lock))
                .await
            {
                Ok(Some(scope)) => break (tx, scope),
                Ok(None) => return Err(PipelineControlError::RepositoryNotFound),
                // A concurrent repository update can invalidate the snapshot taken
                // at the site lock. Restart before authorization or any publication.
                Err(error)
                    if snapshot
                        && retries > 0
                        && error
                            .as_database_error()
                            .and_then(|db| db.code())
                            .as_deref()
                            == Some("40001") =>
                {
                    retries -= 1;
                }
                Err(error) => return Err(error.into()),
            }
        };
        let admin = tx
            .authorize_change_scope(scope, repository, actor, allow_archived)
            .await?;
        Ok((tx, admin))
    }
}

impl UploadTransaction {
    pub(crate) async fn lock_repository_change(
        &mut self,
        repo_id: i64,
    ) -> Result<(), PipelineControlError> {
        self.lock_repository(repo_id, RepositoryLock::Exclusive)
            .await
    }

    async fn lock_repository(
        &mut self,
        repo_id: i64,
        lock: RepositoryLock,
    ) -> Result<(), PipelineControlError> {
        let sql = self.locking_sql(
            "SELECT id FROM repos WHERE id = $1 AND deleted_at = ''",
            match lock {
                RepositoryLock::Shared => {
                    "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' FOR SHARE"
                }
                RepositoryLock::Exclusive => {
                    "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' FOR NO KEY UPDATE"
                }
            },
        );
        let exists: Option<i64> =
            storage_query!(self, sqlx::query_scalar(sql).bind(repo_id), fetch_optional)?;
        if exists.is_none() {
            return Err(PipelineControlError::RepositoryNotFound);
        }
        Ok(())
    }

    pub(crate) async fn authorize_repository_change(
        &mut self,
        repository: &ReadableRepository,
        actor: &Identity,
        allow_archived: bool,
    ) -> Result<bool, PipelineControlError> {
        let scope = self
            .change_scope(repository.id, actor, None)
            .await?
            .ok_or(PipelineControlError::RepositoryNotFound)?;
        self.authorize_change_scope(scope, repository, actor, allow_archived)
            .await
    }

    async fn authorize_change_scope(
        &mut self,
        scope: ChangeScope,
        repository: &ReadableRepository,
        actor: &Identity,
        allow_archived: bool,
    ) -> Result<bool, PipelineControlError> {
        if !scope.matches(repository) {
            return Err(PipelineControlError::RepositoryChanged);
        }
        if !scope.active(actor) || (scope.archived && !allow_archived) {
            return Err(PipelineControlError::Forbidden);
        }
        if let Some(message) = scope.maintenance {
            return Err(PipelineControlError::Maintenance(message));
        }
        match scope.grants(self, actor).await? {
            Some(ChangeGrant::Admin) => Ok(true),
            Some(ChangeGrant::Write) => Ok(false),
            _ => Err(PipelineControlError::Forbidden),
        }
    }
}

async fn retry_source(
    tx: &mut UploadTransaction,
    repo_id: i64,
    pipeline_id: i64,
    can_admin: bool,
) -> Result<PipelineRetrySource, PipelineControlError> {
    let pipeline = load_control_pipeline(tx, repo_id, pipeline_id, can_admin).await?;
    if pipeline.source.trigger == "merge_queue" {
        return Err(PipelineControlError::MergeQueueRetry);
    }
    if pipeline.source.trigger == "redeploy" {
        return Err(PipelineControlError::RedeployUnsupported);
    }
    Ok(pipeline.source)
}

async fn load_control_pipeline(
    tx: &mut UploadTransaction,
    repo_id: i64,
    pipeline_id: i64,
    can_admin: bool,
) -> Result<PipelineForControl, PipelineControlError> {
    let sql = tx.locking_sql(
        "SELECT commit_sha, ref AS reference, workflow, workflow_sha, trigger, status
         FROM pipelines WHERE id = $1 AND repo_id = $2",
        "SELECT commit_sha, ref AS reference, workflow, workflow_sha, trigger, status
         FROM pipelines WHERE id = $1 AND repo_id = $2 FOR NO KEY UPDATE",
    );
    let pipeline: PipelineForControl = storage_query!(
        &mut *tx,
        sqlx::query_as(sql).bind(pipeline_id).bind(repo_id),
        fetch_optional
    )?
    .ok_or(PipelineControlError::PipelineNotFound)?;
    if let Some(tag) = pipeline.source.reference.strip_prefix("refs/tags/") {
        check_tag_write_access(tx, repo_id, tag, can_admin).await?;
    }
    Ok(pipeline)
}

async fn enqueue_manual_event(
    tx: &mut UploadTransaction,
    repository: &ReadableRepository,
    actor: &Identity,
    pipeline_id: i64,
    job_id: i64,
) -> anyhow::Result<()> {
    #[derive(Serialize)]
    struct Repo<'a> {
        id: i64,
        name: &'a str,
        owner: &'a str,
    }
    #[derive(Serialize)]
    struct Event<'a> {
        job_id: i64,
        pipeline_id: i64,
        repo: Repo<'a>,
        triggered_by: &'a str,
    }
    let event = Event {
        job_id,
        pipeline_id,
        repo: Repo {
            id: repository.id,
            name: &repository.name,
            owner: &repository.namespace,
        },
        triggered_by: &actor.username,
    };
    enqueue_webhooks_in_transaction(tx, repository.id, MANUAL_TRIGGER_EVENT, &event).await
}
