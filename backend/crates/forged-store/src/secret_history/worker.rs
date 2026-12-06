use std::time::Duration;

use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};

use crate::{
    Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

use super::{
    AUDIT_FINDINGS_LIMIT, HistoryAuditDetail, JOB_COLUMNS, SecretHistoryFinding, SecretHistoryJob,
    SecretHistoryRepository, history_findings,
};

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

impl Store {
    pub async fn secret_history_work(&self) -> Result<Vec<i64>> {
        let sql = "SELECT repo_id FROM secret_history_scans
                   WHERE (status IN ('queued', 'running') OR cleanup_pending = 1) AND updated_at <= $1
                   ORDER BY updated_at, repo_id LIMIT 32";
        let due = now();
        for_pool!(self, |pool| sqlx::query_scalar(sql)
            .bind(&due)
            .fetch_all(pool)
            .await)
        .context("list due historical secret scans")
    }

    pub async fn secret_history_job(&self, repo_id: i64) -> Result<Option<SecretHistoryJob>> {
        let sql = format!("SELECT {JOB_COLUMNS} FROM secret_history_scans WHERE repo_id = $1");
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .fetch_optional(pool)
            .await)
        .context("load historical secret scan job")
    }

    pub async fn secret_history_repository(
        &self,
        repo_id: i64,
    ) -> Result<Option<SecretHistoryRepository>> {
        let sql = "SELECT CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
                          r.name, r.deleted_at <> '' AS deleted
                   FROM repos r JOIN users u ON u.id = r.owner_id
                   LEFT JOIN orgs o ON o.id = r.org_id WHERE r.id = $1";
        for_pool!(self, |pool| sqlx::query_as(sql)
            .bind(repo_id)
            .fetch_optional(pool)
            .await)
        .context("load historical secret scan repository location")
    }

    pub async fn delay_secret_history(&self, repo_id: i64, delay: Duration) -> Result<()> {
        self.require_write_access()?;
        let current = Utc::now();
        let due = current
            .checked_add_signed(chrono::Duration::from_std(delay)?)
            .context("historical secret scan retry date exceeds range")?;
        let current = current.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let due = due.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let sql = "UPDATE secret_history_scans SET updated_at = $1 WHERE repo_id = $2
                   AND (status IN ('queued', 'running') OR cleanup_pending = 1) AND updated_at <= $3";
        for_pool!(self, |pool| sqlx::query(sql)
            .bind(&due)
            .bind(repo_id)
            .bind(&current)
            .execute(pool)
            .await
            .map(|_| ()))
        .context("delay historical secret scan")
    }

    pub async fn start_secret_history(
        &self,
        job: &SecretHistoryJob,
        total: i64,
        shallow: bool,
    ) -> Result<()> {
        ensure!(total >= 0, "invalid historical secret scan object count");
        if job.status != "queued" {
            return Ok(());
        }
        let mut tx = self.begin_storage_transaction().await?;
        if lock_history_repository(&mut tx, job.repo_id).await? != Some(true) {
            return Ok(());
        }
        let started = now();
        let reason = if shallow { "shallow_history" } else { "" };
        let sql = "UPDATE secret_history_scans SET status = 'running', total_objects = $1,
                       updated_at = $2, snapshot_at = $2, reason = $3
                   WHERE repo_id = $4 AND generation = $5 AND checked_objects = $6 AND status = 'queued'";
        storage_query!(
            &mut tx,
            sqlx::query(sql)
                .bind(total)
                .bind(&started)
                .bind(reason)
                .bind(job.repo_id)
                .bind(job.generation)
                .bind(job.checked_objects),
            execute
        )
        .context("start historical secret scan")?;
        tx.commit()
            .await
            .context("commit historical secret scan snapshot")
    }

    /// Commit one batch and return whether it moved the current generation to a terminal state.
    pub async fn checkpoint_secret_history(
        &self,
        job: &SecretHistoryJob,
        checked: i64,
        skipped: i64,
        findings: &[SecretHistoryFinding],
    ) -> Result<bool> {
        if job.status != "running" {
            return Ok(false);
        }
        ensure!(
            job.checked_objects >= 0
                && (job.checked_objects..=job.total_objects).contains(&checked),
            "invalid historical secret scan offset"
        );
        let done = checked == job.total_objects;
        let advanced = checked - job.checked_objects;
        ensure!(
            (done || advanced > 0)
                && (0..=advanced).contains(&skipped)
                && findings.len() as i64 <= advanced - skipped,
            "invalid historical secret scan batch counts"
        );
        let mut tx = self.begin_storage_transaction().await?;
        if lock_history_repository(&mut tx, job.repo_id).await? != Some(true) {
            return Ok(false);
        }
        let now = now();
        let (status, reason, finished) = if !done {
            ("running", job.reason.as_str(), "")
        } else if !job.reason.is_empty() {
            ("partial", job.reason.as_str(), now.as_str())
        } else if job.skipped_objects > 0 || skipped > 0 {
            ("partial", "object_size_limit", now.as_str())
        } else {
            ("complete", "", now.as_str())
        };
        let sql = format!(
            "UPDATE secret_history_scans SET checked_objects = $1, skipped_objects = skipped_objects + $2,
                 status = $3, updated_at = $4, reason = $5, finished_at = $6, cleanup_pending = $7
             WHERE repo_id = $8 AND generation = $9 AND checked_objects = $10 AND status = 'running'
             RETURNING {JOB_COLUMNS}"
        );
        let current: Option<SecretHistoryJob> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(checked)
                .bind(skipped)
                .bind(status)
                .bind(&now)
                .bind(reason)
                .bind(finished)
                .bind(i64::from(done))
                .bind(job.repo_id)
                .bind(job.generation)
                .bind(job.checked_objects),
            fetch_optional
        )
        .context("advance historical secret scan checkpoint")?;
        let Some(mut current) = current else {
            return Ok(false);
        };
        save_history_findings(&mut tx, &mut current, findings).await?;
        if done {
            audit_finished_history(&mut tx, &current).await?;
        }
        tx.commit()
            .await
            .context("commit historical secret scan checkpoint")?;
        Ok(done)
    }

    /// Finish one active generation and audit the redacted result before releasing it for cleanup.
    pub async fn finish_secret_history(
        &self,
        job: &SecretHistoryJob,
        status: &str,
        reason: &str,
    ) -> Result<bool> {
        ensure!(
            matches!(status, "complete" | "partial" | "failed" | "canceled"),
            "invalid terminal historical secret scan status"
        );
        if !job.active() {
            return Ok(false);
        }
        let mut tx = self.begin_storage_transaction().await?;
        let Some(active) = lock_history_repository(&mut tx, job.repo_id).await? else {
            return Ok(false);
        };
        let (status, reason) = if active {
            (status, reason)
        } else {
            ("canceled", "repository_deleted")
        };
        let finished = now();
        let sql = format!(
            "UPDATE secret_history_scans SET status = $1, reason = $2, updated_at = $3,
                 finished_at = $3, cleanup_pending = 1
             WHERE repo_id = $4 AND generation = $5 AND checked_objects = $6 AND status = $7
             RETURNING {JOB_COLUMNS}"
        );
        let current: Option<SecretHistoryJob> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(status)
                .bind(reason)
                .bind(&finished)
                .bind(job.repo_id)
                .bind(job.generation)
                .bind(job.checked_objects)
                .bind(&job.status),
            fetch_optional
        )
        .context("finish historical secret scan")?;
        let Some(current) = current else {
            return Ok(false);
        };
        audit_finished_history(&mut tx, &current).await?;
        tx.commit()
            .await
            .context("commit finished historical secret scan")?;
        Ok(true)
    }

    pub async fn clear_secret_history_cleanup(&self, job: &SecretHistoryJob) -> Result<()> {
        self.require_write_access()?;
        let sql = "UPDATE secret_history_scans SET cleanup_pending = 0
                   WHERE repo_id = $1 AND generation = $2 AND cleanup_pending = 1
                     AND status NOT IN ('queued', 'running')";
        for_pool!(self, |pool| sqlx::query(sql)
            .bind(job.repo_id)
            .bind(job.generation)
            .execute(pool)
            .await
            .map(|_| ()))
        .context("clear historical secret scan cleanup")
    }
}

async fn lock_history_repository(tx: &mut UploadTransaction, repo_id: i64) -> Result<Option<bool>> {
    // The queue locks the repository before it updates the scan row. Keep the
    // same order in the worker, including when a soft-deleted scan is canceled.
    let sql = tx.locking_sql(
        "SELECT deleted_at = '' FROM repos WHERE id = $1",
        "SELECT deleted_at = '' FROM repos WHERE id = $1 FOR NO KEY UPDATE",
    );
    storage_query!(tx, sqlx::query_scalar(sql).bind(repo_id), fetch_optional)
        .context("lock historical secret scan repository")
}

async fn save_history_findings(
    tx: &mut UploadTransaction,
    job: &mut SecretHistoryJob,
    findings: &[SecretHistoryFinding],
) -> Result<()> {
    if findings.is_empty() {
        return Ok(());
    }
    let source = tx.locking_sql(
        "SELECT json_extract(value, '$.object'), json_extract(value, '$.rule'),
                json_extract(value, '$.kind'), CAST(json_extract(value, '$.line') AS INTEGER)
         FROM json_each($3)",
        "SELECT value->>'object', value->>'rule', value->>'kind', CAST(value->>'line' AS BIGINT)
         FROM jsonb_array_elements(CAST($3 AS jsonb))",
    );
    // WHERE disambiguates SQLite's INSERT SELECT and UPSERT syntax.
    let sql = format!(
        "WITH batch(object_id, rule, kind, line) AS ({source})
         INSERT INTO secret_history_findings (repo_id, generation, object_id, rule, kind, line)
         SELECT $1, $2, object_id, rule, kind, line FROM batch WHERE TRUE
         ON CONFLICT (repo_id, generation, object_id) DO NOTHING"
    );
    let batch = serde_json::to_string(findings).context("serialize redacted secret findings")?;
    macro_rules! insert {
        ($conn:expr) => {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(job.repo_id)
                .bind(job.generation)
                .bind(&batch)
                .execute($conn)
                .await
                .map(|result| result.rows_affected())
        };
    }
    let added = match &mut *tx {
        UploadTransaction::Sqlite(tx) => insert!(&mut **tx),
        UploadTransaction::Postgres(tx) => insert!(&mut **tx),
    }
    .context("save historical secret scan findings")? as i64;
    if added != 0 {
        job.finding_count = storage_query!(
            tx,
            sqlx::query_scalar(
                "UPDATE secret_history_scans SET finding_count = finding_count + $1
                 WHERE repo_id = $2 AND generation = $3 AND checked_objects = $4 AND status = $5
                 RETURNING finding_count"
            )
            .bind(added)
            .bind(job.repo_id)
            .bind(job.generation)
            .bind(job.checked_objects)
            .bind(&job.status),
            fetch_one
        )
        .context("update historical secret scan finding count")?;
    }
    Ok(())
}

async fn audit_finished_history(tx: &mut UploadTransaction, job: &SecretHistoryJob) -> Result<()> {
    let findings = history_findings(tx, job, "", AUDIT_FINDINGS_LIMIT).await?;
    let detail = serde_json::to_string(&HistoryAuditDetail::new(
        job.status == "complete",
        Some(&job.reason),
        &findings,
        Some(job.finding_count),
    ))
    .context("serialize finished historical secret scan audit")?;
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, detail)
             SELECT $1, actor.id, COALESCE(CAST(actor.username AS TEXT), ''), 'repo.secret_scan', 'repo',
                    r.id, CAST(COALESCE(o.name, u.username) AS TEXT) || '/' || r.name, $2
             FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
             LEFT JOIN users actor ON actor.id = $3 AND actor.id > 0
                 AND actor.deleted_at = '' AND actor.retired_at = ''
             WHERE r.id = $4"
        )
        .bind(&job.finished_at)
        .bind(&detail)
        .bind(job.actor_id)
        .bind(job.repo_id),
        execute
    )
    .context("record finished historical secret scan audit")
}
