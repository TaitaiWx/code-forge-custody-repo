use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::{
    Pool, Repository, Store, WorkflowPlan,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_ci::{QueuePipeline, ensure_dispatch_workspace, record_workflow_plan},
};

pub struct ScheduleCheckpoint<'a> {
    pub configuration: &'a str,
    pub checked_through: Timestamp,
}

pub struct ScheduledPipeline<'a> {
    pub commit: &'a str,
    pub minute: Timestamp,
    pub plan: &'a WorkflowPlan,
}

const ACTIVE_REPOSITORY: &str = "SELECT r.id FROM repos r
    JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
    WHERE r.id = $1 AND r.deleted_at = '' AND r.is_archived = 0
      AND r.default_branch = $2 AND r.name = $3
      AND CAST(COALESCE(o.name, u.username) AS TEXT) = $4";

impl Store {
    pub async fn ci_schedulable_repository_ids(&self, after: i64) -> Result<Vec<i64>> {
        let sql = "SELECT r.id FROM repos r JOIN users u ON u.id = r.owner_id
            WHERE r.id > $1 AND r.deleted_at = '' AND r.is_archived = 0
            ORDER BY r.id LIMIT 128";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_scalar(sql).bind(after).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_scalar(sql).bind(after).fetch_all(pool).await,
        }
        .context("list repositories for CI schedules")
    }

    pub async fn schedule_checkpoint(
        &self,
        repository_id: i64,
        workflow: &str,
        configuration: &str,
    ) -> Result<Option<Timestamp>> {
        let sql = "SELECT checked_through FROM ci_schedule_checkpoints
            WHERE repo_id = $1 AND workflow = $2 AND configuration_hash = $3";
        macro_rules! fetch {
            ($pool:expr) => {
                sqlx::query_scalar(sql)
                    .bind(repository_id)
                    .bind(workflow)
                    .bind(configuration)
                    .fetch_optional($pool)
                    .await
            };
        }
        let checked: Option<i64> = match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("read CI schedule checkpoint")?;
        checked
            .map(|timestamp| {
                Timestamp::from_second(timestamp).context("invalid CI schedule checkpoint")
            })
            .transpose()
    }

    /// Commit the due occurrence and its checkpoint together. A duplicate
    /// occurrence can advance the checkpoint because its marker was committed
    /// with the original pipeline.
    pub async fn commit_schedule(
        &self,
        repository: &Repository,
        workflow: &str,
        checkpoint: Option<ScheduleCheckpoint<'_>>,
        pipeline: Option<ScheduledPipeline<'_>>,
    ) -> Result<Option<i64>> {
        self.require_write_access()?;
        let mut tx = self.begin_storage_transaction().await?;
        let lock = match &tx {
            UploadTransaction::Sqlite(_) => ACTIVE_REPOSITORY.to_owned(),
            UploadTransaction::Postgres(_) => format!("{ACTIVE_REPOSITORY} FOR UPDATE OF r"),
        };
        let active: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(lock))
                .bind(repository.id)
                .bind(&repository.default_branch)
                .bind(&repository.name)
                .bind(&repository.namespace),
            fetch_optional
        )
        .context("lock repository for scheduled workflow")?;
        if active.is_none() {
            return Ok(None);
        }

        let mut pipeline_id = None;
        if let Some(pipeline) = pipeline {
            // Lock repository, workspace, and schedule marker in queue-creation order.
            ensure_dispatch_workspace(&mut tx, repository.id).await?;
            let timestamp = Timestamp::from_second(minute_timestamp(pipeline.minute))
                .context("invalid scheduled run minute")?
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string();
            let marker: Option<String> = storage_query!(
                &mut tx,
                sqlx::query_scalar(
                    "INSERT INTO scheduled_runs (repo_id, schedule, last_at) VALUES ($1, $2, $3)
                    ON CONFLICT (repo_id, schedule) DO UPDATE SET last_at = excluded.last_at
                    WHERE scheduled_runs.last_at < excluded.last_at RETURNING last_at"
                )
                .bind(repository.id)
                .bind(format!("workflow:{workflow}"))
                .bind(timestamp),
                fetch_optional
            )
            .context("record scheduled run minute")?;
            if marker.is_some() {
                pipeline_id = Some(
                    record_workflow_plan(
                        &mut tx,
                        QueuePipeline {
                            repo_id: repository.id,
                            commit: pipeline.commit,
                            reference: &repository.default_branch,
                            path: workflow,
                            trigger: "schedule",
                            timestamp: &now(),
                            event_key: None,
                            workflow_sha: "",
                        },
                        pipeline.plan,
                    )
                    .await?
                    .context("scheduled pipeline did not return an ID")?,
                );
            }
        }

        if let Some(checkpoint) = checkpoint {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO ci_schedule_checkpoints (repo_id, workflow, configuration_hash, checked_through)
                    VALUES ($1, $2, $3, $4)
                    ON CONFLICT (repo_id, workflow) DO UPDATE SET
                        configuration_hash = excluded.configuration_hash,
                        checked_through = excluded.checked_through
                    WHERE ci_schedule_checkpoints.checked_through < excluded.checked_through"
                )
                .bind(repository.id)
                .bind(workflow)
                .bind(checkpoint.configuration)
                .bind(minute_timestamp(checkpoint.checked_through)),
                execute
            )
            .context("advance CI schedule checkpoint")?;
        }
        tx.commit().await.context("commit scheduled workflow")?;
        if pipeline_id.is_some() {
            self.runner_dispatch.notify_one();
        }
        Ok(pipeline_id)
    }
}

fn minute_timestamp(at: Timestamp) -> i64 {
    at.as_second().div_euclid(60) * 60
}
