use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};

use crate::{
    Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub enum BackupMirrorAttempt {
    AlreadySent,
    RetryLater,
    Started(i64),
}

impl Store {
    /// The caller holds the storage maintenance lock shared with the Go worker.
    pub async fn start_backup_mirror(
        &self,
        target: &str,
        file: &str,
        at: DateTime<Utc>,
    ) -> Result<BackupMirrorAttempt> {
        let mut tx = self.begin_storage_transaction().await?;
        let cutoff = (at - TimeDelta::hours(1))
            .format("%Y-%m-%dT%H:%M:%S%.9f")
            .to_string();
        let recorded_at = at.format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string();
        let previous: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT status FROM backup_mirror_runs WHERE target = $1 AND backup_file = $2
                 AND (status = 'ok' OR (status IN ('failed', 'running') AND rtrim(started_at, 'Z') >= $3))
                 ORDER BY CASE WHEN status = 'ok' THEN 0 ELSE 1 END, id DESC LIMIT 1"
            )
            .bind(target)
            .bind(file)
            .bind(&cutoff),
            fetch_optional
        )?;
        if let Some(previous) = previous {
            return Ok(if previous == "ok" {
                BackupMirrorAttempt::AlreadySent
            } else {
                BackupMirrorAttempt::RetryLater
            });
        }
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE backup_mirror_runs
                 SET status = 'failed', finished_at = $3, notes = 'mirror attempt interrupted'
                 WHERE target = $1 AND backup_file = $2 AND status = 'running'"
            )
            .bind(target)
            .bind(file)
            .bind(&recorded_at),
            execute
        )?;
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO backup_mirror_runs (target, backup_file, started_at, status)
                 VALUES ($1, $2, $3, 'running') RETURNING id"
            )
            .bind(target)
            .bind(file)
            .bind(&recorded_at),
            fetch_one
        )?;
        tx.commit().await.context("commit backup mirror attempt")?;
        Ok(BackupMirrorAttempt::Started(id))
    }

    pub async fn finish_backup_mirror(&self, id: i64, result: Result<i64, &str>) -> Result<()> {
        let (status, bytes, notes) = match result {
            Ok(bytes) => ("ok", bytes, ""),
            Err(error) => ("failed", 0, error),
        };
        let mut tx = self.begin_storage_transaction().await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE backup_mirror_runs SET finished_at = $2, status = $3, bytes_sent = $4, notes = $5
                 WHERE id = $1 AND status = 'running'"
            )
            .bind(id)
            .bind(now())
            .bind(status)
            .bind(bytes)
            .bind(notes),
            execute
        )?;
        tx.commit().await.context("commit backup mirror result")
    }
}
