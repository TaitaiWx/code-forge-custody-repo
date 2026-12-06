use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::{
    Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub(crate) const TERMINAL_CI_PIPELINE: &str = "p.status IN ('success', 'failure', 'canceled')
    AND NOT EXISTS (SELECT 1 FROM merge_queue_entries q
                    WHERE q.pipeline_id = p.id AND q.status IN ('queued', 'checking'))";

#[derive(Clone, Copy)]
pub enum StorageMaintenanceJob {
    CiArtifactRetention,
    CiLogRetention,
    RegistryCollection,
    RegistryScrub,
    RepositorySize,
    TrashPurge,
}

impl StorageMaintenanceJob {
    fn kind(self) -> &'static str {
        match self {
            Self::CiArtifactRetention => "artifact_prune",
            Self::CiLogRetention => "log_prune",
            Self::RegistryCollection => "orphan_gc",
            Self::RegistryScrub => "scrub",
            Self::RepositorySize => "repo_size",
            Self::TrashPurge => "trash_purge",
        }
    }
}

impl Store {
    /// The caller holds the maintenance lock shared with the Go scheduler.
    pub async fn storage_maintenance_due(
        &self,
        job: StorageMaintenanceJob,
        not_before: DateTime<Utc>,
    ) -> Result<bool> {
        let sql =
            "SELECT status, started_at FROM storage_jobs WHERE kind = $1 ORDER BY id DESC LIMIT 1";
        let last: Option<(String, String)> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(job.kind())
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(job.kind())
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read last storage maintenance result")?;
        Ok(last.is_none_or(|(status, at)| {
            let finished = status == "ok"
                || (status == "failed"
                    && !matches!(
                        job,
                        StorageMaintenanceJob::RegistryCollection
                            | StorageMaintenanceJob::TrashPurge
                            | StorageMaintenanceJob::CiLogRetention
                            | StorageMaintenanceJob::CiArtifactRetention
                    ));
            !finished || !DateTime::parse_from_rfc3339(&at).is_ok_and(|at| at >= not_before)
        }))
    }

    pub async fn start_storage_maintenance(&self, job: StorageMaintenanceJob) -> Result<i64> {
        self.require_write_access()?;
        let sql = "INSERT INTO storage_jobs (kind, started_at, status)
                   VALUES ($1, $2, 'running') RETURNING id";
        let at = now();
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sql)
                    .bind(job.kind())
                    .bind(at)
                    .fetch_one(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sql)
                    .bind(job.kind())
                    .bind(at)
                    .fetch_one(pool)
                    .await
            }
        }
        .context("start storage maintenance job")
    }

    pub async fn finish_storage_maintenance(
        &self,
        kind: StorageMaintenanceJob,
        job: i64,
        ok: bool,
        seen: i64,
        acted: i64,
        notes: &str,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        record_result(&mut tx, job, ok, seen, acted, notes).await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "DELETE FROM storage_jobs WHERE kind = $1 AND id NOT IN (
                    SELECT id FROM storage_jobs WHERE kind = $1 ORDER BY id DESC LIMIT 200
                )"
            )
            .bind(kind.kind()),
            execute
        )?;
        tx.commit()
            .await
            .context("commit storage maintenance history")
    }
}

pub(crate) async fn record_result(
    tx: &mut UploadTransaction,
    id: i64,
    ok: bool,
    seen: i64,
    acted: i64,
    notes: &str,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "UPDATE storage_jobs SET finished_at = $2, status = $3,
                    items_seen = $4, items_acted = $5, notes = $6 WHERE id = $1"
        )
        .bind(id)
        .bind(now())
        .bind(if ok { "ok" } else { "failed" })
        .bind(seen)
        .bind(acted)
        .bind(notes),
        execute
    )
    .context("finish storage maintenance job")
}
