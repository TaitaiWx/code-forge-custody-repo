use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};

use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
};

/// The immutable workflow and Git inputs of the pipeline validating a queued
/// candidate. Caller obtains the job names from the queue policy under lock.
pub struct QueueScanInput<'a> {
    pub pipeline_id: i64,
    pub repo_id: i64,
    pub candidate_sha: &'a str,
    pub base_sha: &'a str,
    pub workflow: &'a str,
    pub dependency_job: &'a str,
    pub sast_job: &'a str,
    /// SHA-256 hex of the advisory endpoint as canonicalized by the rescan worker.
    pub advisory_source: Option<&'a str>,
    pub now: DateTime<Utc>,
    pub deadline: DateTime<Utc>,
    pub rescan_interval: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueScanDecision {
    Ready,
    Waiting,
    Blocked(&'static str),
}

#[derive(sqlx::FromRow)]
struct Pipeline {
    commit_sha: String,
    workflow_sha: String,
    workflow: String,
    trigger: String,
    status: String,
    finished_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Job {
    id: i64,
    name: String,
    matrix_key: String,
    status: String,
    exit_code: i64,
}

impl Job {
    fn name(&self) -> &str {
        if self.matrix_key.is_empty() {
            return &self.name;
        }
        self.name
            .strip_suffix(')')
            .and_then(|name| name.strip_suffix(&self.matrix_key))
            .and_then(|name| name.strip_suffix(" ("))
            .unwrap_or(&self.name)
    }

    fn succeeded(&self) -> bool {
        self.status == "success" && self.exit_code == 0
    }
}

fn scan_job_attempts(jobs: &[Job], name: &str) -> Vec<(i64, bool)> {
    jobs.iter()
        .filter(|job| job.name() == name)
        .map(|job| (job.id, job.succeeded()))
        .collect()
}

#[derive(sqlx::FromRow)]
struct DependencyReport {
    job_id: i64,
    package_count: i64,
    finding_count: i64,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct AdvisoryRescan {
    job_id: i64,
    source: String,
    status: String,
    checked_at: String,
    finding_count: i64,
}

#[derive(sqlx::FromRow)]
struct SastReport {
    job_id: i64,
    complete: bool,
    scanned_files: i64,
    finding_count: i64,
}

impl Store {
    /// Check the candidate and reports as one snapshot. The final publisher
    /// runs the same checker with its reservation held through publication.
    pub async fn merge_queue_scan_gates(
        &self,
        input: QueueScanInput<'_>,
    ) -> Result<QueueScanDecision> {
        let mut tx = self.begin_authorization_snapshot().await?;
        let decision = merge_queue_scan_gates_in(&mut tx, input).await?;
        tx.commit()
            .await
            .context("release merge queue scan gate locks")?;
        Ok(decision)
    }
}

pub(crate) async fn merge_queue_scan_gates_in(
    tx: &mut UploadTransaction,
    input: QueueScanInput<'_>,
) -> Result<QueueScanDecision> {
    use QueueScanDecision::*;

    let lock = tx.locking_sql("", " FOR SHARE OF p");
    let sql = format!(
        "SELECT p.commit_sha, p.workflow_sha, p.workflow, p.trigger, p.status, p.finished_at
        FROM pipelines p WHERE p.id = $1 AND p.repo_id = $2{lock}"
    );
    let pipeline: Option<Pipeline> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(input.pipeline_id)
            .bind(input.repo_id),
        fetch_optional
    )
    .context("lock the merge queue validation pipeline")?;
    let Some(pipeline) = pipeline else {
        return Ok(Blocked("merge result pipeline is missing"));
    };
    if pipeline.commit_sha != input.candidate_sha
        || pipeline.workflow_sha != input.base_sha
        || pipeline.workflow != input.workflow
        || pipeline.trigger != "merge_queue"
    {
        return Ok(Blocked(
            "validation pipeline does not match the merge candidate",
        ));
    }
    match pipeline.status.as_str() {
        "success" => {
            let finished = pipeline.finished_at.as_deref().and_then(timestamp);
            if finished.is_none_or(|finished| finished > input.deadline) {
                return Ok(Blocked("merge result pipeline timed out"));
            }
        }
        "failure" => return Ok(Blocked("merge result pipeline failure")),
        "canceled" => return Ok(Blocked("merge result pipeline canceled")),
        _ if input.now > input.deadline => return Ok(Blocked("merge result pipeline timed out")),
        _ => return Ok(Waiting),
    }
    if input.dependency_job.is_empty() && input.sast_job.is_empty() {
        return Ok(Ready);
    }

    let lock = tx.locking_sql("", " FOR SHARE OF j");
    let sql = format!(
        "SELECT j.id, j.name, j.matrix_key, j.status, j.exit_code
        FROM jobs j WHERE j.pipeline_id = $1 ORDER BY j.id{lock}"
    );
    let jobs: Vec<Job> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(input.pipeline_id),
        fetch_all
    )
    .context("lock the merge queue validation job attempts")?;
    if !input.dependency_job.is_empty() {
        let decision = dependency_gate(tx, &input, &jobs).await?;
        if decision != Ready {
            return Ok(decision);
        }
    }
    if !input.sast_job.is_empty() {
        return sast_gate(tx, &input, &jobs).await;
    }
    Ok(Ready)
}

async fn dependency_gate(
    tx: &mut UploadTransaction,
    input: &QueueScanInput<'_>,
    jobs: &[Job],
) -> Result<QueueScanDecision> {
    use QueueScanDecision::*;
    let source = input.advisory_source.filter(|source| !source.is_empty());
    if source.is_some() && input.now >= input.deadline {
        return Ok(Blocked("required dependency advisory rescan timed out"));
    }
    let variants = scan_job_attempts(jobs, input.dependency_job);
    if variants.is_empty() {
        return Ok(Blocked("required dependency scan job is missing"));
    }
    let lock = tx.locking_sql("", " FOR SHARE OF d");
    let sql = format!("SELECT d.job_id, d.package_count, d.finding_count, d.created_at
        FROM dependency_reports d JOIN jobs j ON j.id = d.job_id AND j.runner_token_hash = d.attempt_token_hash
        WHERE j.pipeline_id = $1 ORDER BY d.job_id{lock}");
    let reports: Vec<DependencyReport> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(input.pipeline_id),
        fetch_all
    )
    .context("lock dependency reports for the current job attempts")?;
    let reports: BTreeMap<_, _> = reports
        .into_iter()
        .map(|report| (report.job_id, report))
        .collect();

    let (rescans, stale_at) = if source.is_some() {
        ensure!(
            !input.rescan_interval.is_zero(),
            "invalid dependency rescan freshness interval"
        );
        let interval = TimeDelta::from_std(input.rescan_interval)
            .context("dependency rescan interval out of range")?;
        let stale_at = input
            .now
            .checked_sub_signed(interval)
            .context("dependency rescan freshness cutoff out of range")?;
        let lock = tx.locking_sql("", " FOR SHARE OF r");
        let sql = format!(
            "SELECT r.job_id, r.source, r.status, r.checked_at, r.finding_count
            FROM dependency_rescans r JOIN dependency_reports d ON d.job_id = r.job_id
            JOIN jobs j ON j.id = d.job_id AND j.runner_token_hash = d.attempt_token_hash
            WHERE j.pipeline_id = $1 ORDER BY r.job_id{lock}"
        );
        let rescans: Vec<AdvisoryRescan> = storage_query!(
            &mut *tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(input.pipeline_id),
            fetch_all
        )
        .context("lock dependency advisory results for the current job attempts")?;
        // The compatible Go worker already prioritizes rows associated with
        // active queue pipelines and claims stale or changed-source reports.
        (
            rescans
                .into_iter()
                .map(|scan| (scan.job_id, scan))
                .collect::<BTreeMap<_, _>>(),
            stale_at,
        )
    } else {
        (BTreeMap::new(), input.now)
    };
    let mut waiting = false;
    for (job_id, succeeded) in variants {
        let Some(report) = reports.get(&job_id) else {
            return Ok(Blocked(
                "required dependency scan did not produce a complete, successful report",
            ));
        };
        if report.finding_count != 0 {
            return Ok(Blocked("required dependency scan found vulnerabilities"));
        }
        let created = timestamp(&report.created_at);
        if !succeeded || report.package_count <= 0 || created.is_none() {
            return Ok(Blocked(
                "required dependency scan did not produce a complete, successful report",
            ));
        }
        if let Some(source) = source {
            let Some(rescan) = rescans.get(&job_id) else {
                return Ok(Blocked(
                    "required dependency report has no stored inventory for advisory rescan",
                ));
            };
            if rescan.source == source && rescan.finding_count != 0 {
                return Ok(Blocked(
                    "required dependency advisory rescan found vulnerabilities",
                ));
            }
            waiting |= rescan.source != source
                || rescan.status != "complete"
                || timestamp(&rescan.checked_at)
                    .is_none_or(|checked| checked <= stale_at || Some(checked) < created);
        }
    }
    Ok(if waiting { Waiting } else { Ready })
}

async fn sast_gate(
    tx: &mut UploadTransaction,
    input: &QueueScanInput<'_>,
    jobs: &[Job],
) -> Result<QueueScanDecision> {
    use QueueScanDecision::*;
    let variants = scan_job_attempts(jobs, input.sast_job);
    if variants.is_empty() {
        return Ok(Blocked("required SAST scan job is missing"));
    }
    let lock = tx.locking_sql("", " FOR SHARE OF s");
    let sql = format!("SELECT s.job_id, s.complete <> 0 AS complete, s.scanned_files, s.finding_count
        FROM sast_reports s JOIN jobs j ON j.id = s.job_id AND j.runner_token_hash = s.attempt_token_hash
        WHERE j.pipeline_id = $1 ORDER BY s.job_id{lock}");
    let reports: Vec<SastReport> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(input.pipeline_id),
        fetch_all
    )
    .context("lock SAST reports for the current job attempts")?;
    let reports: BTreeMap<_, _> = reports
        .into_iter()
        .map(|report| (report.job_id, report))
        .collect();
    for (job_id, succeeded) in variants {
        let Some(report) = reports.get(&job_id) else {
            return Ok(Blocked("required SAST report is missing"));
        };
        if !succeeded || !report.complete || report.scanned_files <= 0 {
            return Ok(Blocked(
                "required SAST scan did not produce a complete, successful report",
            ));
        }
        if report.finding_count != 0 {
            return Ok(Blocked("required SAST scan found issues"));
        }
    }
    Ok(Ready)
}

fn timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.to_utc())
}
