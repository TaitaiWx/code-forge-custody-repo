use std::time::Duration;

use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use sha2::{Digest, Sha256};

use crate::{Pool, Store, catalog::now, runner_scheduler::settle_pipeline};

pub const RUNNER_JOB_LEASE: Duration = Duration::from_secs(60);
pub const MAX_RUNNER_LOG_LINES: usize = 128;
pub const MAX_RUNNER_LOG_LINE_BYTES: usize = 16 << 10;

// An instance runner has neither scope ID. A runner with both IDs has no access.
pub(crate) const RUNNER_JOB_SCOPE: &str = "COALESCE(rr.disabled_reason, '') = ''
    AND r.deleted_at = ''
    AND (rr.repo_id IS NULL OR rr.org_id IS NULL)
    AND (rr.repo_id IS NULL OR rr.repo_id = r.id)
    AND (rr.org_id IS NULL OR rr.org_id = r.org_id)";
pub(crate) const DISPATCHABLE_RUNNER_PIPELINE: &str =
    "p.status IN ('pending', 'running', 'awaiting_approval')";

const LEASE_IDENTITY: &str = "jobs.id = $1 AND jobs.runner_id = $2 AND jobs.runner_token_hash = $3
    AND jobs.runner_lease_until > $4";

pub struct RunnerJobLog<'a> {
    pub stream: &'a str,
    pub line: &'a str,
}

pub enum RunnerCompletion {
    Rejected,
    Replayed,
    Recorded {
        pipeline_id: i64,
        finished_at: String,
    },
}

#[derive(sqlx::FromRow)]
pub struct RunnerJobContext {
    pub pipeline_id: i64,
    pub repo_id: i64,
    pub repo_owner: String,
    pub repo_name: String,
    pub org_id: Option<i64>,
    pub commit_sha: String,
    pub reference: String,
    pub trigger: String,
    pub workflow: String,
    pub workflow_sha: String,
    pub deployment_id: Option<i64>,
    pub has_secrets: bool,
}

pub(crate) fn runner_job_token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn runner_lease_predicate() -> String {
    format!(
        "{LEASE_IDENTITY} AND EXISTS (
            SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
            JOIN runners rr ON rr.id = jobs.runner_id AND {RUNNER_JOB_SCOPE}
            WHERE p.id = jobs.pipeline_id AND
                (jobs.status <> 'running' OR {DISPATCHABLE_RUNNER_PIPELINE})
        )"
    )
}

async fn lock_runner_job(
    transaction: &mut sqlx::PgConnection,
    runner_id: i64,
    job_id: i64,
    hash: &str,
) -> Result<bool> {
    let id: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM jobs WHERE id = $1 AND runner_id = $2 AND runner_token_hash = $3
         FOR NO KEY UPDATE",
    )
    .bind(job_id)
    .bind(runner_id)
    .bind(hash)
    .fetch_optional(transaction)
    .await
    .context("lock claimed Runner job")?;
    Ok(id.is_some())
}

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

macro_rules! record_deployment {
    ($tx:ident, $pipeline_id:expr, $deployment_id:expr, $state:expr, $finished:expr) => {{
        if let Some(deployment_id) = $deployment_id.filter(|id| *id > 0) {
            let deployment_state = if $state == "success" {
                "success"
            } else {
                "failed"
            };
            let updated = sqlx::query(
                "UPDATE deployments SET state = $1, updated_at = $2, finished_at = $2
                 WHERE id = $3 AND pipeline_id = $4 AND state = 'in_progress'
                   AND ($1 = 'failed' OR NOT EXISTS (
                       SELECT 1 FROM jobs WHERE pipeline_id = $4 AND runner_deployment_id = $3
                         AND status <> 'success'))",
            )
            .bind(deployment_state)
            .bind($finished)
            .bind(deployment_id)
            .bind($pipeline_id)
            .execute(&mut *$tx)
            .await
            .context("record runner deployment result")?;
            if updated.rows_affected() > 0 {
                sqlx::query(crate::notifications::Event::Deployment.sql())
                    .bind(deployment_id)
                    .bind(0_i64)
                    .bind($finished)
                    .execute(&mut *$tx)
                    .await?;
            }
        }
    }};
}

macro_rules! advance_after_result {
    ($tx:ident, $pipeline_id:expr, $finished:expr) => {{
        let sql = format!(
            "UPDATE pipelines AS p SET dispatch_ready = 1
             WHERE p.id = $1 AND {DISPATCHABLE_RUNNER_PIPELINE}
               AND (p.started_at IS NULL OR p.dispatch_until <> 0 OR p.dispatch_token <> ''
                    OR EXISTS (SELECT 1 FROM jobs WHERE pipeline_id = $1
                               AND status NOT IN ('success','failure','canceled')))"
        );
        let pending = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind($pipeline_id)
            .execute(&mut *$tx)
            .await
            .context("wake pipeline after external job")?
            .rows_affected()
            > 0;
        if !pending {
            let _ = settle_pipeline!($tx, $pipeline_id, $finished, false);
        }
        pending
    }};
}

impl Store {
    pub fn runner_job_canceled(&self, job_id: i64) -> impl Future<Output = ()> + 'static {
        self.pending_reads
            .runner_leases
            .join(job_id)
            .notified_owned()
    }

    pub async fn check_runner_lease(
        &self,
        runner_id: i64,
        job_id: i64,
        token: &str,
    ) -> Result<Option<String>> {
        let sql = format!("SELECT status FROM jobs WHERE {}", runner_lease_predicate());
        let hash = runner_job_token_hash(token);
        let at = Timestamp::now().as_millisecond();
        for_pool!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(job_id)
            .bind(runner_id)
            .bind(&hash)
            .bind(at)
            .fetch_optional(pool)
            .await)
        .context("check runner job lease")
    }

    pub async fn renew_runner_lease(
        &self,
        runner_id: i64,
        job_id: i64,
        token: &str,
    ) -> Result<bool> {
        self.require_write_access()?;
        let sql = format!(
            "UPDATE jobs SET runner_lease_until = $5 WHERE status = 'running' AND {}",
            runner_lease_predicate()
        );
        let hash = runner_job_token_hash(token);
        macro_rules! renew {
            ($tx:expr) => {{
                let mut tx = $tx;
                let at = Timestamp::now();
                let expires_at = (at + RUNNER_JOB_LEASE).as_millisecond();
                let result = sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(job_id)
                    .bind(runner_id)
                    .bind(&hash)
                    .bind(at.as_millisecond())
                    .bind(expires_at)
                    .execute(&mut *tx)
                    .await
                    .context("renew runner job lease")?;
                tx.commit().await?;
                Ok(result.rows_affected() == 1)
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => renew!(pool.begin_with("BEGIN IMMEDIATE").await?),
            Pool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                if !lock_runner_job(&mut tx, runner_id, job_id, &hash).await? {
                    return Ok(false);
                }
                renew!(tx)
            }
        }
    }

    /// Resolve the immutable checkout metadata in the same snapshot as the running lease.
    pub async fn runner_job_context(
        &self,
        runner_id: i64,
        job_id: i64,
        token: &str,
    ) -> Result<Option<RunnerJobContext>> {
        let sql = format!(
            "SELECT p.id AS pipeline_id, p.repo_id, COALESCE(o.name, u.username) AS repo_owner,
                    r.name AS repo_name, r.org_id, p.commit_sha, p.ref AS reference, p.trigger,
                    p.workflow, p.workflow_sha, jobs.runner_deployment_id AS deployment_id,
                    EXISTS (SELECT 1 FROM ci_secrets s WHERE s.repo_id = p.repo_id) AS has_secrets
             FROM jobs JOIN pipelines p ON p.id = jobs.pipeline_id
             JOIN repos r ON r.id = p.repo_id
             JOIN users u ON u.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id
             JOIN runners rr ON rr.id = jobs.runner_id AND {RUNNER_JOB_SCOPE}
             WHERE {LEASE_IDENTITY} AND jobs.status = 'running' AND {DISPATCHABLE_RUNNER_PIPELINE}"
        );
        let hash = runner_job_token_hash(token);
        let at = Timestamp::now().as_millisecond();
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(job_id)
            .bind(runner_id)
            .bind(&hash)
            .bind(at)
            .fetch_optional(pool)
            .await)
        .context("load runner job context")
    }

    /// Authorize reading or uploading data while an external job is running.
    pub async fn active_runner_job_for_token(&self, token: &str) -> Result<Option<i64>> {
        self.runner_job_for_token(token, "running").await
    }

    /// Authorize cache publication after the successful result was recorded.
    pub async fn successful_runner_job_for_token(&self, token: &str) -> Result<Option<i64>> {
        self.runner_job_for_token(token, "success").await
    }

    async fn runner_job_for_token(&self, token: &str, status: &str) -> Result<Option<i64>> {
        let sql = format!(
            "SELECT j.id FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
             JOIN repos r ON r.id = p.repo_id
             JOIN runners rr ON rr.id = j.runner_id AND {RUNNER_JOB_SCOPE}
             WHERE j.runner_token_hash = $1 AND j.runner_lease_until > $2 AND j.status = $3
                 AND (j.status = 'success' OR {DISPATCHABLE_RUNNER_PIPELINE})"
        );
        let hash = runner_job_token_hash(token);
        let at = Timestamp::now().as_millisecond();
        for_pool!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(&hash)
            .bind(at)
            .bind(status)
            .fetch_optional(pool)
            .await)
        .context("resolve job token")
    }

    pub async fn append_runner_job_logs(
        &self,
        runner_id: i64,
        job_id: i64,
        token: &str,
        logs: &[RunnerJobLog<'_>],
    ) -> Result<bool> {
        self.require_write_access()?;
        ensure!(
            logs.len() <= MAX_RUNNER_LOG_LINES,
            "too many runner log lines"
        );
        ensure!(
            logs.iter()
                .all(|log| log.line.len() <= MAX_RUNNER_LOG_LINE_BYTES),
            "runner log line too long"
        );
        let hash = runner_job_token_hash(token);
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM jobs WHERE status = 'running' AND {})",
            runner_lease_predicate()
        );
        macro_rules! append {
            ($tx:expr) => {{
                let mut tx = $tx;
                // Hold the claimed job row while allocating log sequence numbers.
                let active: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(job_id)
                    .bind(runner_id)
                    .bind(&hash)
                    .bind(Timestamp::now().as_millisecond())
                    .fetch_one(&mut *tx)
                    .await
                    .context("check runner lease before appending logs")?;
                if !active {
                    return Ok(false);
                }
                let first_seq: i64 = sqlx::query_scalar(
                    "SELECT COALESCE(MAX(seq) + 1, 0) FROM job_logs WHERE job_id = $1",
                )
                .bind(job_id)
                .fetch_one(&mut *tx)
                .await
                .context("allocate runner log sequence")?;

                for (offset, log) in logs.iter().enumerate() {
                    let seq = first_seq
                        .checked_add(offset as i64)
                        .context("runner log sequence exhausted")?;
                    let stream = match log.stream {
                        "stdout" | "stderr" | "system" => log.stream,
                        _ => "stdout",
                    };
                    sqlx::query(
                        "INSERT INTO job_logs (job_id, seq, timestamp, stream, line)
                         VALUES ($1, $2, $3, $4, $5)",
                    )
                    .bind(job_id)
                    .bind(seq)
                    .bind(now())
                    .bind(stream)
                    .bind(log.line)
                    .execute(&mut *tx)
                    .await
                    .context("write external job log")?;
                }
                tx.commit().await.context("commit external job logs")?;
                Ok(true)
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => append!(pool.begin_with("BEGIN IMMEDIATE").await?),
            Pool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                if !lock_runner_job(&mut tx, runner_id, job_id, &hash).await? {
                    return Ok(false);
                }
                append!(tx)
            }
        }
    }

    /// Accept an exact retry of a saved terminal result within its lease window.
    pub async fn complete_external_job(
        &self,
        runner_id: i64,
        job_id: i64,
        token: &str,
        status: &str,
        exit_code: i64,
    ) -> Result<RunnerCompletion> {
        self.require_write_access()?;
        ensure!(
            matches!(status, "success" | "failure" | "canceled"),
            "invalid terminal status {status:?}"
        );
        let hash = runner_job_token_hash(token);
        let predicate = runner_lease_predicate();
        let sql = format!(
            "UPDATE jobs SET status = $5, exit_code = $6, finished_at = $7, runner_lease_until = $8
             WHERE status = 'running' AND {predicate} RETURNING pipeline_id, runner_deployment_id"
        );
        macro_rules! complete {
            ($tx:expr) => {{
                let mut tx = $tx;
                let at = Timestamp::now();
                let timing = forged_concurrency::CiTiming::capture();
                let finished_at = now();
                let updated: Option<(i64, Option<i64>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(job_id)
                    .bind(runner_id)
                    .bind(&hash)
                    .bind(at.as_millisecond())
                    .bind(status)
                    .bind(exit_code)
                    .bind(&finished_at)
                    .bind((at + RUNNER_JOB_LEASE).as_millisecond())
                    .fetch_optional(&mut *tx)
                    .await
                    .context("complete external job")?;
                let Some((pipeline_id, deployment_id)) = updated else {
                    let retry = format!(
                        "SELECT EXISTS (SELECT 1 FROM jobs WHERE {predicate}
                            AND status = $5 AND exit_code = $6)"
                    );
                    let accepted: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(retry))
                        .bind(job_id)
                        .bind(runner_id)
                        .bind(&hash)
                        .bind(at.as_millisecond())
                        .bind(status)
                        .bind(exit_code)
                        .fetch_one(&mut *tx)
                        .await
                        .context("check external job result retry")?;
                    return Ok(if accepted {
                        RunnerCompletion::Replayed
                    } else {
                        RunnerCompletion::Rejected
                    });
                };
                record_deployment!(tx, pipeline_id, deployment_id, status, &finished_at);
                let pending = advance_after_result!(tx, pipeline_id, &finished_at);
                tx.commit().await.context("commit external job result")?;
                timing.record("finished", job_id);
                if pending {
                    self.runner_dispatch.notify_one();
                }
                self.runner_jobs.notify_waiters();
                Ok(RunnerCompletion::Recorded {
                    pipeline_id,
                    finished_at,
                })
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => complete!(pool.begin_with("BEGIN IMMEDIATE").await?),
            Pool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                // Cancellation and pipeline dispatch take this lock before touching the jobs.
                let lock = format!(
                    "SELECT p.id FROM pipelines p JOIN jobs ON jobs.pipeline_id = p.id
                     WHERE {predicate} FOR NO KEY UPDATE OF p"
                );
                let locked: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(lock))
                    .bind(job_id)
                    .bind(runner_id)
                    .bind(&hash)
                    .bind(Timestamp::now().as_millisecond())
                    .fetch_optional(&mut *tx)
                    .await
                    .context("lock pipeline for external job completion")?;
                if locked.is_none() || !lock_runner_job(&mut tx, runner_id, job_id, &hash).await? {
                    return Ok(RunnerCompletion::Rejected);
                }
                complete!(tx)
            }
        }
    }

    /// Fail interrupted jobs while preserving their runner assignments for history.
    pub async fn expire_runner_leases(&self, at: Timestamp) -> Result<()> {
        self.require_write_access()?;
        const EXPIRED: &str = "status = 'running'
            AND (runner_id IS NOT NULL OR runner_token_hash <> '') AND runner_lease_until <= $1";
        let update = format!(
            "UPDATE jobs SET status = 'failure', exit_code = 1, finished_at = $2,
                             runner_token_hash = '', runner_lease_until = 0 WHERE {EXPIRED}"
        );
        let sql = match &self.pool {
            Pool::Sqlite(_) => format!("{update} RETURNING id, pipeline_id, runner_deployment_id"),
            Pool::Postgres(_) => format!(
                "WITH due_pipelines AS (
                     SELECT p.id FROM pipelines p
                     WHERE EXISTS (SELECT 1 FROM jobs WHERE pipeline_id = p.id AND {EXPIRED})
                     ORDER BY p.id FOR NO KEY UPDATE OF p SKIP LOCKED
                 )
                 {update} AND pipeline_id IN (SELECT id FROM due_pipelines)
                 RETURNING id, pipeline_id, runner_deployment_id"
            ),
        };
        macro_rules! expire {
            ($tx:expr) => {{
                let mut tx = $tx;
                let finished_at = now();
                let jobs: Vec<(i64, i64, Option<i64>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(at.as_millisecond())
                    .bind(&finished_at)
                    .fetch_all(&mut *tx)
                    .await
                    .context("fail expired external jobs")?;
                let mut affected = std::collections::BTreeSet::new();
                for (job_id, pipeline_id, deployment_id) in jobs {
                    sqlx::query(
                        "INSERT INTO job_logs (job_id, seq, timestamp, stream, line)
                         VALUES ($1, (SELECT COALESCE(MAX(seq) + 1, 0)
                                      FROM job_logs WHERE job_id = $1), $2,
                                 'system', 'Runner lease expired. Check any external effects before retrying.')",
                    )
                    .bind(job_id)
                    .bind(now())
                    .execute(&mut *tx)
                    .await
                    .context("log expired runner lease")?;
                    record_deployment!(tx, pipeline_id, deployment_id, "failure", &finished_at);
                    affected.insert(pipeline_id);
                }
                let mut pending = false;
                for &id in &affected {
                    pending |= advance_after_result!(tx, id, &finished_at);
                }
                tx.commit().await.context("commit expired runner leases")?;
                if pending { self.runner_dispatch.notify_one(); }
                if !affected.is_empty() {
                    self.runner_jobs.notify_waiters();
                }
                Ok(())
            }};
        }
        for_pool!(self, |pool| expire!(pool.begin().await?))
    }
}
