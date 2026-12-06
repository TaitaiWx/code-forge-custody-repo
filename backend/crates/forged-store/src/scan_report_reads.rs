use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{DependencyRescanFinding, Pool, Store, pipeline_read::VISIBLE_REPOSITORY};

// SAST findings retain writer-only access after a repository is archived.
const SAST_WRITER: &str = "SELECT r.id FROM repos r
    JOIN users actor ON actor.id = $2 AND actor.id > 0
        AND actor.deleted_at = '' AND actor.retired_at = ''
    WHERE r.id = $1 AND r.deleted_at = ''
      AND (actor.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = actor.id)
           OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = r.org_id
                    AND m.user_id = actor.id AND m.role IN ('owner', 'admin', 'member'))
           OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = r.id
                    AND c.user_id = actor.id AND c.perm IN ('write', 'admin')))";

#[derive(Serialize, sqlx::FromRow)]
pub struct DependencyScanReport {
    job_id: i64,
    job_name: String,
    job_status: String,
    package_count: i64,
    finding_count: i64,
    created_at: String,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    rescan: Option<AdvisorySummary>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    findings: Option<Vec<DependencyRescanFinding>>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rescan_findings: Vec<DependencyRescanFinding>,
}

#[derive(sqlx::FromRow)]
struct DependencyReportRow {
    #[sqlx(flatten)]
    report: DependencyScanReport,
    rescan_source: Option<String>,
    rescan_status: Option<String>,
    rescan_checked_at: String,
    rescan_finding_count: i64,
    rescan_detail: Option<String>,
    report_detail: Option<String>,
}

#[derive(Serialize)]
struct AdvisorySummary {
    status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    checked_at: String,
    finding_count: i64,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SastScanReport {
    job_id: i64,
    job_name: String,
    job_status: String,
    scanner: String,
    scanned_files: i64,
    complete: bool,
    finding_count: i64,
    created_at: String,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    findings: Option<Vec<SastFinding>>,
}

#[derive(sqlx::FromRow)]
struct SastReportRow {
    #[sqlx(flatten)]
    report: SastScanReport,
    report_detail: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct SastFinding {
    tool: String,
    rule: String,
    severity: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    path: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    line: i64,
}

fn is_zero(line: &i64) -> bool {
    *line == 0
}

macro_rules! read_rows {
    ($store:expr, $sql:expr, $repo:expr, $actor:expr, $pipeline:expr, $job:expr) => {{
        macro_rules! fetch {
            ($pool:expr) => {{
                let query = sqlx::query_as(sqlx::AssertSqlSafe($sql))
                    .bind($repo)
                    .bind($actor)
                    .bind($pipeline);
                let query = match $job {
                    Some(job) => query.bind(job),
                    None => query,
                };
                query.fetch_all($pool).await
            }};
        }
        match &$store.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
    }};
}

impl Store {
    pub async fn can_read_sast_scan_reports(&self, repo_id: i64, actor_id: i64) -> Result<bool> {
        let sql = format!("SELECT EXISTS ({SAST_WRITER})");
        macro_rules! read {
            ($pool:expr) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo_id)
                    .bind(actor_id)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => read!(pool),
            Pool::Postgres(pool) => read!(pool),
        }
        .context("check repository writer access to SAST reports")
    }

    pub async fn dependency_scan_reports(
        &self,
        repo_id: i64,
        actor_id: i64,
        pipeline_id: i64,
        job_id: Option<i64>,
        advisory_source: Option<&str>,
    ) -> Result<Vec<DependencyScanReport>> {
        let (details, filter) = if job_id.is_some() {
            (
                "d.findings AS report_detail, a.findings AS rescan_detail",
                "AND j.id = $4",
            )
        } else {
            (
                "CAST(NULL AS TEXT) AS report_detail, CAST(NULL AS TEXT) AS rescan_detail",
                "",
            )
        };
        let sql = format!("WITH visible_repo AS ({VISIBLE_REPOSITORY})
            SELECT j.id AS job_id, j.name AS job_name, j.status AS job_status,
                   d.package_count, d.finding_count, d.created_at,
                   a.source AS rescan_source, a.status AS rescan_status,
                   COALESCE(a.checked_at, '') AS rescan_checked_at,
                   COALESCE(a.finding_count, 0) AS rescan_finding_count, {details}
            FROM pipelines p JOIN visible_repo r ON r.id = p.repo_id
            JOIN jobs j ON j.pipeline_id = p.id
            JOIN dependency_reports d ON d.job_id = j.id AND d.attempt_token_hash = j.runner_token_hash
            LEFT JOIN dependency_rescans a ON a.job_id = d.job_id
            WHERE p.id = $3 {filter} ORDER BY j.id");
        let rows: Vec<DependencyReportRow> =
            read_rows!(self, sql, repo_id, actor_id, pipeline_id, job_id)
                .context("load pipeline dependency scan reports")?;
        rows.into_iter()
            .map(|row| row.into_report(advisory_source))
            .collect()
    }

    pub async fn sast_scan_reports(
        &self,
        repo_id: i64,
        actor_id: i64,
        pipeline_id: i64,
        job_id: Option<i64>,
    ) -> Result<Vec<SastScanReport>> {
        let (details, filter) = if job_id.is_some() {
            ("s.findings AS report_detail", "AND j.id = $4")
        } else {
            ("CAST(NULL AS TEXT) AS report_detail", "")
        };
        let sql = format!("WITH writable_repo AS ({SAST_WRITER})
            SELECT j.id AS job_id, j.name AS job_name, j.status AS job_status, s.scanner,
                   s.scanned_files, (s.complete <> 0) AS complete, s.finding_count, s.created_at, {details}
            FROM pipelines p JOIN writable_repo r ON r.id = p.repo_id
            JOIN jobs j ON j.pipeline_id = p.id
            JOIN sast_reports s ON s.job_id = j.id AND s.attempt_token_hash = j.runner_token_hash
            WHERE p.id = $3 {filter} ORDER BY j.id");
        let rows: Vec<SastReportRow> =
            read_rows!(self, sql, repo_id, actor_id, pipeline_id, job_id)
                .context("load pipeline SAST scan reports")?;
        rows.into_iter()
            .map(|row| {
                let mut report = row.report;
                report.findings = decode_findings(row.report_detail.as_deref())?;
                Ok(report)
            })
            .collect()
    }
}

impl DependencyReportRow {
    fn into_report(self, advisory_source: Option<&str>) -> Result<DependencyScanReport> {
        let mut report = self.report;
        report.findings = decode_findings(self.report_detail.as_deref())?;
        let Some(source) = self.rescan_source.as_deref() else {
            return Ok(report);
        };
        match advisory_source {
            None if source.is_empty() => return Ok(report),
            Some(expected) if expected != source => {
                report.rescan = Some(AdvisorySummary {
                    status: "pending".into(),
                    checked_at: String::new(),
                    finding_count: 0,
                });
                return Ok(report);
            }
            _ => {}
        }
        if !self.rescan_checked_at.is_empty() {
            report.rescan_findings =
                decode_findings(self.rescan_detail.as_deref())?.unwrap_or_default();
        }
        report.rescan = Some(AdvisorySummary {
            status: self.rescan_status.context("missing advisory scan status")?,
            checked_at: self.rescan_checked_at,
            finding_count: self.rescan_finding_count,
        });
        Ok(report)
    }
}

fn decode_findings<T: serde::de::DeserializeOwned>(
    findings: Option<&str>,
) -> Result<Option<Vec<T>>> {
    findings
        .map(|json| serde_json::from_str(json).context("decode scan findings"))
        .transpose()
}
