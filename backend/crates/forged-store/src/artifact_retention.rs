use anyhow::{Context, Result, ensure};
use jiff::Timestamp;

use crate::{
    Pool, Store,
    lfs_write::{UploadTransaction, storage_query},
    object_migration::ci_artifact_keys,
    storage_maintenance::TERMINAL_CI_PIPELINE,
};

#[derive(sqlx::FromRow)]
pub struct ArtifactDeletion {
    pub id: i64,
    pipeline_id: i64,
    job_id: i64,
    storage_path: String,
}

#[derive(PartialEq, Eq)]
pub enum ArtifactDeletionState {
    Referenced,
    PendingUpload,
    Unreferenced,
}

impl ArtifactDeletion {
    /// Only canonical locations are persisted in the deletion queue.
    pub fn object(&self) -> Option<(bool, &str)> {
        let (local, remote) = ci_artifact_keys(self.pipeline_id, self.job_id, &self.storage_path)?;
        match self.storage_path.strip_prefix("s3:") {
            Some(key) if key == remote => Some((true, key)),
            None if self.storage_path == local => Some((false, &self.storage_path)),
            _ => None,
        }
    }
}

const UNPINNED: &str = "NOT EXISTS (SELECT 1 FROM release_artifacts b WHERE b.artifact_id = a.id OR b.signature_id = a.id)
    AND NOT EXISTS (SELECT 1 FROM deployments d WHERE d.artifact_id = a.id OR d.signature_id = a.id)";
impl Store {
    pub async fn expired_ci_artifacts(&self, cutoff: Timestamp, after: i64) -> Result<Vec<i64>> {
        let query = format!(
            "SELECT a.id FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id
             WHERE a.id > $1 AND rtrim(a.created_at, 'Z') < $2 AND {UNPINNED} AND {TERMINAL_CI_PIPELINE}
                AND (p.finished_at IS NULL OR rtrim(p.finished_at, 'Z') < $2)
             ORDER BY a.id LIMIT 128"
        );
        let before = cutoff.strftime("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(query))
                    .bind(after)
                    .bind(&before)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(query))
                    .bind(after)
                    .bind(&before)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list expired CI artifacts")
    }

    /// Retire a download and record its bytes for reclamation atomically.
    pub async fn retire_expired_ci_artifact(&self, id: i64, cutoff: Timestamp) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let lock = tx.locking_sql("", " FOR UPDATE OF p, a");
        let sql = format!(
            "SELECT a.pipeline_id, a.job_id, a.storage_path, a.created_at, p.finished_at
             FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id
             WHERE a.id = $1 AND {UNPINNED} AND {TERMINAL_CI_PIPELINE}{lock}"
        );
        let row: Option<(i64, i64, String, String, Option<String>)> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
            fetch_optional
        )?;
        let Some((pipeline, job, location, created, completed)) = row else {
            return Ok(false);
        };
        if !before(&created, cutoff) || completed.is_some_and(|time| !before(&time, cutoff)) {
            return Ok(false);
        }

        let (local, remote) =
            ci_artifact_keys(pipeline, job, &location).context("invalid artifact location")?;
        let canonical = if let Some(key) = location.strip_prefix("s3:") {
            ensure!(key == remote, "invalid shared artifact location");
            location
        } else {
            local
        };
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO ci_artifact_deletions (id, pipeline_id, job_id, storage_path)
                 VALUES ($1, $2, $3, $4) ON CONFLICT(storage_path)
                 DO UPDATE SET next_attempt_at = 0"
            )
            .bind(id)
            .bind(pipeline)
            .bind(job)
            .bind(&canonical),
            execute
        )?;
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM ci_artifacts WHERE id = $1").bind(id),
            execute
        )?;
        tx.commit()
            .await
            .context("commit expired artifact deletion record")?;
        Ok(true)
    }

    pub async fn due_ci_artifact_deletions(&self, at: Timestamp) -> Result<Vec<ArtifactDeletion>> {
        let sql = "SELECT id, pipeline_id, job_id, storage_path FROM ci_artifact_deletions
                   WHERE next_attempt_at <= $1 ORDER BY next_attempt_at, id LIMIT 64";
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(at.as_millisecond())
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(at.as_millisecond())
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list pending artifact deletions")
    }

    pub async fn ci_artifact_deletion_state(
        &self,
        entry: &ArtifactDeletion,
    ) -> Result<ArtifactDeletionState> {
        let (remote, key) = entry.object().context("invalid queued artifact location")?;
        // Publication switches a pending upload into a retained reference in
        // one transaction. Inspect both sets in the same database snapshot.
        let query = "SELECT storage_path, FALSE AS pending
                     FROM ci_artifacts WHERE pipeline_id = $1 AND job_id = $2
                     UNION ALL
                     SELECT storage_path, TRUE FROM ci_artifact_pending_objects
                     WHERE storage_path = $3";
        let locations: Vec<(String, bool)> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(query)
                    .bind(entry.pipeline_id)
                    .bind(entry.job_id)
                    .bind(&entry.storage_path)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(query)
                    .bind(entry.pipeline_id)
                    .bind(entry.job_id)
                    .bind(&entry.storage_path)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("check retained and pending artifact references")?;
        if locations.iter().any(|(location, pending)| {
            !pending
                && location.starts_with("s3:") == remote
                && ci_artifact_keys(entry.pipeline_id, entry.job_id, location).is_some_and(
                    |(local, shared)| if remote { shared == key } else { local == key },
                )
        }) {
            return Ok(ArtifactDeletionState::Referenced);
        }

        Ok(if locations.iter().any(|(_, pending)| *pending) {
            ArtifactDeletionState::PendingUpload
        } else {
            ArtifactDeletionState::Unreferenced
        })
    }

    pub async fn finish_ci_artifact_deletion(
        &self,
        entry: &ArtifactDeletion,
        retry: Option<Timestamp>,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        if let Some(at) = retry {
            storage_query!(
                &mut tx,
                sqlx::query("UPDATE ci_artifact_deletions SET next_attempt_at = $2 WHERE id = $1")
                    .bind(entry.id)
                    .bind(at.as_millisecond()),
                execute
            )?;
        } else {
            storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM ci_artifact_deletions WHERE id = $1").bind(entry.id),
                execute
            )?;
        }
        tx.commit()
            .await
            .context("commit artifact cleanup progress")
    }
}

fn before(value: &str, cutoff: Timestamp) -> bool {
    value
        .parse::<Timestamp>()
        .is_ok_and(|timestamp| timestamp < cutoff)
}
