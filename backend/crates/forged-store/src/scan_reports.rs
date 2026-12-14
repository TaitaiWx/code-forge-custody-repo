use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::{
    Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    runner_lease::{DISPATCHABLE_RUNNER_PIPELINE, RUNNER_JOB_SCOPE, runner_job_token_hash},
};

pub enum CiScanReport<'a> {
    Dependency {
        package_count: i64,
        finding_count: i64,
        findings: &'a str,
        inventory: &'a str,
    },
    Sast {
        scanner: &'a str,
        scanned_files: i64,
        complete: bool,
        finding_count: i64,
        findings: &'a str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CiScanWrite {
    Created,
    Unchanged,
    Conflict,
    LeaseLost,
    Maintenance,
}

impl Store {
    /// Seal a normalized scan report against the current job lease. A new job
    /// attempt may replace a previous attempt's report and advisory inventory.
    pub async fn save_ci_scan_report(
        &self,
        job_id: i64,
        token: &str,
        digest: [u8; 32],
        report: CiScanReport<'_>,
    ) -> Result<CiScanWrite> {
        let mut tx = self.begin_storage_transaction().await?;
        let maintenance: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)"
            ),
            fetch_one
        )
        .context("check scan report write availability")?;
        if maintenance {
            return Ok(CiScanWrite::Maintenance);
        }
        let attempt = runner_job_token_hash(token);
        if !lock_scan_job(&mut tx, job_id, &attempt).await? {
            return Ok(CiScanWrite::LeaseLost);
        }
        let digest = hex::encode(digest);
        let created_at = now();
        let (written, digest_sql, inventory) = match report {
            CiScanReport::Dependency {
                package_count,
                finding_count,
                findings,
                inventory,
            } => {
                let written: Option<i64> = storage_query!(
                    &mut tx,
                    sqlx::query_scalar(
                        "INSERT INTO dependency_reports (job_id, content_digest, package_count,
                             finding_count, findings, created_at, attempt_token_hash)
                         VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT(job_id) DO UPDATE SET
                             content_digest = excluded.content_digest, package_count = excluded.package_count,
                             finding_count = excluded.finding_count, findings = excluded.findings,
                             created_at = excluded.created_at, attempt_token_hash = excluded.attempt_token_hash
                         WHERE dependency_reports.attempt_token_hash <> excluded.attempt_token_hash
                         RETURNING job_id",
                    )
                    .bind(job_id).bind(&digest).bind(package_count).bind(finding_count)
                    .bind(findings).bind(&created_at).bind(&attempt),
                    fetch_optional
                ).context("write dependency scan report")?;
                (
                    written.is_some(),
                    "SELECT content_digest FROM dependency_reports WHERE job_id = $1",
                    Some(inventory),
                )
            }
            CiScanReport::Sast {
                scanner,
                scanned_files,
                complete,
                finding_count,
                findings,
            } => {
                let written: Option<i64> = storage_query!(
                    &mut tx,
                    sqlx::query_scalar(
                        "INSERT INTO sast_reports (job_id, content_digest, scanner, scanned_files,
                             complete, finding_count, findings, created_at, attempt_token_hash)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ON CONFLICT(job_id) DO UPDATE SET
                             content_digest = excluded.content_digest, scanner = excluded.scanner,
                             scanned_files = excluded.scanned_files, complete = excluded.complete,
                             finding_count = excluded.finding_count, findings = excluded.findings,
                             created_at = excluded.created_at, attempt_token_hash = excluded.attempt_token_hash
                         WHERE sast_reports.attempt_token_hash <> excluded.attempt_token_hash
                         RETURNING job_id",
                    )
                    .bind(job_id).bind(&digest).bind(scanner).bind(scanned_files).bind(i64::from(complete))
                    .bind(finding_count).bind(findings).bind(&created_at).bind(&attempt),
                    fetch_optional
                ).context("write SAST scan report")?;
                (
                    written.is_some(),
                    "SELECT content_digest FROM sast_reports WHERE job_id = $1",
                    None,
                )
            }
        };
        if !written {
            let existing: String = storage_query!(
                &mut tx,
                sqlx::query_scalar(digest_sql).bind(job_id),
                fetch_one
            )
            .context("compare scan report against the current attempt")?;
            if existing != digest {
                return Ok(CiScanWrite::Conflict);
            }
        }
        if let Some(inventory) = inventory {
            if written {
                storage_query!(
                    &mut tx,
                    sqlx::query("DELETE FROM dependency_rescans WHERE job_id = $1").bind(job_id),
                    execute
                )
                .context("discard advisory results from the previous attempt")?;
            }
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO dependency_rescans (job_id, inventory, due_at)
                             VALUES ($1, $2, $3) ON CONFLICT(job_id) DO NOTHING"
                )
                .bind(job_id)
                .bind(inventory)
                .bind(Timestamp::now().as_millisecond()),
                execute
            )
            .context("schedule advisory rescan")?;
        }
        tx.commit().await.context("commit scan report")?;
        Ok(if written {
            CiScanWrite::Created
        } else {
            CiScanWrite::Unchanged
        })
    }
}

#[derive(sqlx::FromRow, PartialEq, Eq)]
struct ScanLease {
    repo_id: i64,
    runner_id: i64,
    pipeline_id: i64,
}

async fn load_scan_lease(
    tx: &mut UploadTransaction,
    job_id: i64,
    attempt: &str,
) -> Result<Option<ScanLease>> {
    let sql = format!(
        "SELECT r.id AS repo_id, rr.id AS runner_id, p.id AS pipeline_id
         FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
         JOIN repos r ON r.id = p.repo_id
         JOIN runners rr ON rr.id = j.runner_id AND {RUNNER_JOB_SCOPE}
         WHERE j.id = $1 AND j.status = 'running' AND j.runner_token_hash = $2
           AND j.runner_lease_until > $3 AND {DISPATCHABLE_RUNNER_PIPELINE}"
    );
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(job_id)
            .bind(attempt)
            .bind(Timestamp::now().as_millisecond()),
        fetch_optional
    )
    .context("authorize scan report job lease")
}

async fn lock_scan_job(tx: &mut UploadTransaction, job_id: i64, attempt: &str) -> Result<bool> {
    let Some(lease) = load_scan_lease(tx, job_id, attempt).await? else {
        return Ok(false);
    };
    if let UploadTransaction::Postgres(connection) = tx {
        // Match repository, Runner, pipeline and job lock ordering used by CI
        // uploads and cancellation. The job lock serializes first uploads.
        for (sql, id) in [
            (
                "SELECT id FROM repos WHERE id = $1 FOR SHARE",
                lease.repo_id,
            ),
            (
                "SELECT id FROM runners WHERE id = $1 FOR SHARE",
                lease.runner_id,
            ),
            (
                "SELECT id FROM pipelines WHERE id = $1 FOR SHARE",
                lease.pipeline_id,
            ),
            (
                "SELECT id FROM jobs WHERE id = $1 FOR NO KEY UPDATE",
                job_id,
            ),
        ] {
            sqlx::query(sql)
                .bind(id)
                .execute(&mut **connection)
                .await
                .context("lock scan report job lease")?;
        }
        return Ok(load_scan_lease(tx, job_id, attempt).await? == Some(lease));
    }
    Ok(true)
}
