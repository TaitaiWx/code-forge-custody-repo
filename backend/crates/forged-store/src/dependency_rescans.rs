use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::{Pool, Store};

pub const DEPENDENCY_RESCAN_TIMEOUT: Duration = Duration::from_secs(180);
pub const DEPENDENCY_RESCAN_MAX_FINDINGS: usize = 500;
const RESCAN_LEASE: TimeDelta = TimeDelta::seconds(210);
const QUEUE_PRIORITY_MS: i64 = 30_000;

#[derive(sqlx::FromRow)]
pub struct DependencyRescanClaim {
    pub job_id: i64,
    pub inventory: String,
    lease_token: String,
}

#[derive(Deserialize, Serialize)]
pub struct DependencyRescanPackage {
    pub name: String,
    pub version: String,
    pub ecosystem: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

#[derive(Deserialize, Serialize)]
pub struct DependencyRescanFinding {
    pub id: String,
    pub ecosystem: String,
    pub package: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

#[derive(Default)]
pub struct DependencyRecheckResult {
    pub finding_count: i64,
    pub findings: Vec<DependencyRescanFinding>,
}

macro_rules! rescan_query {
    ($store:expr, $query:expr, execute) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).execute(pool).await.map(|_| ()),
            Pool::Postgres(pool) => ($query).execute(pool).await.map(|_| ()),
        }
    };
    ($store:expr, $query:expr, fetch_optional) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).fetch_optional(pool).await,
            Pool::Postgres(pool) => ($query).fetch_optional(pool).await,
        }
    };
}

impl Store {
    /// Claim one due rescan for the current job attempt. Merge candidates get
    /// a bounded head start, after which the oldest due inventory wins.
    pub async fn claim_dependency_rescan(
        &self,
        source: &str,
        now: DateTime<Utc>,
        interval: Duration,
    ) -> Result<Option<DependencyRescanClaim>> {
        self.require_write_access()?;
        let interval =
            TimeDelta::from_std(interval).context("dependency rescan interval out of range")?;
        let stale_at = now
            .checked_sub_signed(interval)
            .context("dependency rescan freshness cutoff out of range")?;
        let lease_until = now
            .checked_add_signed(RESCAN_LEASE)
            .context("dependency rescan lease out of range")?;
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow!("create dependency rescan lease token: {error}"))?;
        let token = hex::encode(random);
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE OF a SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE dependency_rescans SET lease_token = $1, lease_until = $2
             WHERE job_id = (
                 SELECT a.job_id FROM dependency_rescans a
                 JOIN dependency_reports d ON d.job_id = a.job_id
                 JOIN jobs j ON j.id = d.job_id AND j.runner_token_hash = d.attempt_token_hash
                 JOIN pipelines p ON p.id = j.pipeline_id
                 JOIN repos r ON r.id = p.repo_id
                 WHERE (a.due_at <= $3 OR a.source <> $4 OR (a.status = 'complete' AND a.checked_at <= $5))
                   AND a.lease_until <= $3 AND j.status IN ('success','failure')
                   AND p.status IN ('success','failure') AND r.deleted_at = ''
                 ORDER BY (CASE WHEN a.due_at > $3 THEN $3 ELSE a.due_at END) - CASE WHEN EXISTS (
                     SELECT 1 FROM merge_queue_entries q
                     WHERE q.pipeline_id = p.id AND q.status IN ('queued','checking')
                 ) THEN $6 ELSE 0 END, a.job_id
                 LIMIT 1{lock}
             ) AND (due_at <= $3 OR source <> $4 OR (status = 'complete' AND checked_at <= $5))
               AND lease_until <= $3
             RETURNING job_id, inventory, lease_token"
        );
        rescan_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(token)
                .bind(lease_until.timestamp_millis())
                .bind(now.timestamp_millis())
                .bind(source)
                .bind(stale_at.to_rfc3339_opts(SecondsFormat::Nanos, true))
                .bind(QUEUE_PRIORITY_MS),
            fetch_optional
        )
        .context("claim due dependency advisory rescan")
    }

    pub async fn release_dependency_rescan(&self, claim: &DependencyRescanClaim) -> Result<()> {
        self.require_write_access()?;
        rescan_query!(
            self,
            sqlx::query(
                "UPDATE dependency_rescans SET lease_until = 0, lease_token = ''
                WHERE job_id = $1 AND lease_token = $2"
            )
            .bind(claim.job_id)
            .bind(&claim.lease_token),
            execute
        )
        .context("release dependency advisory rescan lease")
    }

    pub async fn complete_dependency_rescan(
        &self,
        claim: &DependencyRescanClaim,
        source: &str,
        now: DateTime<Utc>,
        next: DateTime<Utc>,
        report: &DependencyRecheckResult,
    ) -> Result<()> {
        self.require_write_access()?;
        ensure!(
            report.finding_count >= 0
                && report.findings.len() as i64
                    == report
                        .finding_count
                        .min(DEPENDENCY_RESCAN_MAX_FINDINGS as i64),
            "invalid dependency advisory finding count"
        );
        let findings = serde_json::to_string(&report.findings)
            .context("encode dependency advisory findings")?;
        rescan_query!(
            self,
            sqlx::query(
                "UPDATE dependency_rescans SET source = $1, status = 'complete', checked_at = $2,
                finding_count = $3, findings = $4, due_at = $5, lease_until = 0, lease_token = ''
                WHERE job_id = $6 AND lease_token = $7 AND lease_until > $8"
            )
            .bind(source)
            .bind(now.to_rfc3339_opts(SecondsFormat::Nanos, true))
            .bind(report.finding_count)
            .bind(findings)
            .bind(next.timestamp_millis())
            .bind(claim.job_id)
            .bind(&claim.lease_token)
            .bind(now.timestamp_millis()),
            execute
        )
        .context("complete dependency advisory rescan")
    }

    /// Preserve previously checked findings from the same mirror for display.
    /// Merge eligibility requires a fresh successful status.
    pub async fn fail_dependency_rescan(
        &self,
        claim: &DependencyRescanClaim,
        source: &str,
        now: DateTime<Utc>,
        retry: DateTime<Utc>,
    ) -> Result<()> {
        self.require_write_access()?;
        rescan_query!(
            self,
            sqlx::query(
                "UPDATE dependency_rescans SET status = 'unavailable',
                checked_at = CASE WHEN source = $1 THEN checked_at ELSE '' END,
                finding_count = CASE WHEN source = $1 THEN finding_count ELSE 0 END,
                findings = CASE WHEN source = $1 THEN findings ELSE '[]' END,
                source = $1, due_at = $2, lease_until = 0, lease_token = ''
                WHERE job_id = $3 AND lease_token = $4 AND lease_until > $5"
            )
            .bind(source)
            .bind(retry.timestamp_millis())
            .bind(claim.job_id)
            .bind(&claim.lease_token)
            .bind(now.timestamp_millis()),
            execute
        )
        .context("mark dependency advisory rescan unavailable")
    }
}
