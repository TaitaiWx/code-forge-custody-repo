use anyhow::{Context, Result};
use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};

use super::{OrganizationResourceError, OrganizationResourceRead, StorageUsage, query_pool};
use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
};

const MAX_USAGE_DAYS: i64 = 366;
const RETAIN_PRECEDING_DAYS: jiff::SignedDuration = jiff::SignedDuration::from_hours(399 * 24);
const PRUNE_BATCH_SIZE: u64 = 1000;

#[derive(Deserialize, Serialize)]
pub struct OrganizationUsageHistory {
    pub org_id: i64,
    pub tracked_since: String,
    pub from: Date,
    pub until: Date,
    pub days: Vec<OrganizationUsageDay>,
}

#[derive(Deserialize, Serialize)]
pub struct OrganizationUsageDay {
    pub date: Date,
    pub storage: Option<StorageSample>,
    pub ci: Option<CiUsageTotals>,
}

#[derive(Deserialize, Serialize)]
pub struct StorageSample {
    pub observed_at: String,
    #[serde(flatten)]
    pub usage: StorageUsage,
}

#[derive(Deserialize, Serialize, sqlx::FromRow)]
pub struct CiUsageTotals {
    pub attempts_started: i64,
    pub attempts_finished: i64,
    pub interrupted_attempts: i64,
    pub local_run_ms: i64,
    pub runner_run_ms: i64,
}

#[derive(sqlx::FromRow)]
struct UsageRow {
    day_ms: i64,
    observed_ms: Option<i64>,
    #[sqlx(flatten)]
    storage: StorageUsage,
    #[sqlx(flatten)]
    ci: CiUsageTotals,
}

impl OrganizationResourceRead {
    pub async fn usage_history(
        mut self,
        from: Date,
        until: Date,
    ) -> Result<OrganizationUsageHistory, OrganizationResourceError> {
        let history = load_usage_history(&mut self.tx, self.org_id, from, until).await?;
        self.tx.commit().await?;
        Ok(history)
    }
}

pub(super) async fn load_usage_history(
    tx: &mut UploadTransaction,
    org_id: i64,
    from: Date,
    until: Date,
) -> Result<OrganizationUsageHistory, OrganizationResourceError> {
    if !(1..=MAX_USAGE_DAYS).contains(&(until.duration_since(from).as_hours() / 24)) {
        return Err(OrganizationResourceError::InvalidRange);
    }
    let (tracked_ms, created_at): (i64, String) = storage_query!(
        &mut *tx,
        sqlx::query_as(
            "SELECT u.tracked_since_ms, o.created_at FROM organization_usage_state u
                            JOIN orgs o ON o.id = $1 AND o.parent_id IS NULL WHERE u.id = 1"
        )
        .bind(org_id),
        fetch_optional
    )
    .context("read organization usage start")?
    .ok_or(OrganizationResourceError::NotFound)?;
    let created_ms = created_at
        .parse::<Timestamp>()
        .map(|date| date.as_millisecond())
        .unwrap_or(i64::MIN);
    let tracked = usage_timestamp(tracked_ms.max(created_ms))?;
    let tracked_date = jiff::tz::Offset::UTC.to_datetime(tracked).date();
    let cutoff = jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date() - RETAIN_PRECEDING_DAYS;

    let rows: Vec<UsageRow> = storage_query!(
        tx,
        sqlx::query_as(USAGE_HISTORY)
            .bind(day_millis(from))
            .bind(day_millis(until))
            .bind(org_id),
        fetch_all
    )
    .context("read organization usage history")?;
    let mut days = Vec::with_capacity(rows.len());
    for row in rows {
        let date = jiff::tz::Offset::UTC
            .to_datetime(usage_timestamp(row.day_ms)?)
            .date();
        let storage = match row.observed_ms {
            Some(observed_ms) if date >= cutoff => {
                let quota_bytes = row.storage.quota_bytes;
                Some(StorageSample {
                    observed_at: format_usage_timestamp(usage_timestamp(observed_ms)?),
                    usage: row.storage.with_quota(quota_bytes)?,
                })
            }
            _ => None,
        };
        days.push(OrganizationUsageDay {
            date,
            storage,
            ci: (date >= tracked_date && date >= cutoff).then_some(row.ci),
        });
    }
    Ok(OrganizationUsageHistory {
        org_id,
        tracked_since: format_usage_timestamp(tracked),
        from,
        until,
        days,
    })
}

impl Store {
    pub async fn record_organization_storage_samples(&self) -> Result<()> {
        self.require_write_access()?;
        let date = jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date();
        let mut after = 0i64;
        let mut failure = None;
        loop {
            let candidates: Vec<i64> = query_pool!(
                self,
                sqlx::query_scalar("SELECT o.id FROM orgs o
                    WHERE o.parent_id IS NULL AND o.id > $1 AND NOT EXISTS (
                        SELECT 1 FROM organization_storage_samples WHERE org_id = o.id AND day_ms = $2
                    ) ORDER BY o.id LIMIT 128")
                    .bind(after)
                    .bind(day_millis(date)),
                fetch_all
            )
            .context("list organizations missing a storage sample")?;
            if candidates.is_empty() {
                break;
            }
            for id in candidates {
                if jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date() != date {
                    return failure.map_or(Ok(()), Err);
                }
                if let Err(error) = self.record_organization_storage_sample(id, date).await {
                    failure
                        .get_or_insert_with(|| error.context(format!("sample organization {id}")));
                }
                after = id;
            }
        }
        failure.map_or(Ok(()), Err)
    }

    async fn record_organization_storage_sample(&self, id: i64, date: Date) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = tx.locking_sql(
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR NO KEY UPDATE",
        );
        let quota: Option<i64> =
            storage_query!(&mut tx, sqlx::query_scalar(sql).bind(id), fetch_optional)?;
        let Some(quota) = quota else {
            return Ok(());
        };
        let at = Timestamp::now();
        if jiff::tz::Offset::UTC.to_datetime(at).date() != date {
            return Ok(());
        }
        let workspace = format!("org:{id}");
        let usage = tx.organization_storage_usage_at(&workspace, id, at).await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO organization_storage_samples
                    (org_id, day_ms, observed_ms, quota_bytes, git_bytes, lfs_bytes, release_bytes,
                     artifact_bytes, cache_bytes, package_bytes, reserved_bytes)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (org_id, day_ms) DO NOTHING"
            )
            .bind(id)
            .bind(day_millis(date))
            .bind(at.as_millisecond())
            .bind(quota)
            .bind(usage.git_bytes)
            .bind(usage.lfs_bytes)
            .bind(usage.release_bytes)
            .bind(usage.artifact_bytes)
            .bind(usage.cache_bytes)
            .bind(usage.package_bytes)
            .bind(usage.reserved_bytes),
            execute
        )?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn prune_organization_usage(&self, now: Timestamp) -> Result<()> {
        self.require_write_access()?;
        let cutoff =
            day_millis(jiff::tz::Offset::UTC.to_datetime(now).date() - RETAIN_PRECEDING_DAYS);
        for sql in [
            "DELETE FROM organization_storage_samples WHERE (org_id, day_ms) IN (
                SELECT org_id, day_ms FROM organization_storage_samples WHERE day_ms < $1
                ORDER BY day_ms LIMIT $2)",
            "DELETE FROM organization_ci_attempts WHERE id IN (
                SELECT id FROM organization_ci_attempts WHERE finished_ms < $1
                ORDER BY finished_ms LIMIT $2)",
        ] {
            loop {
                macro_rules! prune {
                    ($pool:expr) => {
                        sqlx::query(sql)
                            .bind(cutoff)
                            .bind(PRUNE_BATCH_SIZE as i64)
                            .execute($pool)
                            .await
                            .map(|result| result.rows_affected())
                    };
                }
                let changed = match &self.pool {
                    crate::Pool::Sqlite(pool) => prune!(pool),
                    crate::Pool::Postgres(pool) => prune!(pool),
                }
                .context("prune expired organization usage")?;
                if changed < PRUNE_BATCH_SIZE {
                    break;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn day_millis(day: Date) -> i64 {
    jiff::tz::Offset::UTC
        .to_timestamp(day.at(0, 0, 0, 0))
        .unwrap()
        .as_millisecond()
}

fn usage_timestamp(ms: i64) -> Result<Timestamp> {
    Timestamp::from_millisecond(ms).context("invalid organization usage timestamp")
}

fn format_usage_timestamp(at: Timestamp) -> String {
    let raw = at.strftime("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    format!("{}Z", raw.trim_end_matches('0').trim_end_matches('.'))
}

// Charge runtime only after an attempt is finalized, splitting that runtime
// between every UTC day the attempt overlaps.
const USAGE_HISTORY: &str = "WITH RECURSIVE bounds(from_ms, until_ms, org_id) AS (
    SELECT CAST($1 AS BIGINT), CAST($2 AS BIGINT), CAST($3 AS BIGINT)
), days(day_ms) AS (
    SELECT from_ms FROM bounds
    UNION ALL SELECT day_ms + 86400000 FROM days, bounds WHERE day_ms + 86400000 < until_ms
), slices(day_ms, executor, started_ms, finished_ms, outcome) AS (
    SELECT CASE WHEN started_ms < from_ms THEN from_ms ELSE started_ms - (started_ms % 86400000) END,
           executor, started_ms, finished_ms, outcome
    FROM organization_ci_attempts a JOIN bounds b ON a.org_id = b.org_id
    WHERE started_ms < until_ms AND (finished_ms >= from_ms OR (finished_ms IS NULL AND started_ms >= from_ms))
    UNION ALL
    SELECT day_ms + 86400000, executor, started_ms, finished_ms, outcome
    FROM slices, bounds WHERE day_ms + 86400000 < until_ms AND finished_ms >= day_ms + 86400000
), clipped AS (
    SELECT day_ms, executor, outcome,
        CASE WHEN started_ms >= day_ms THEN 1 ELSE 0 END AS started,
        CASE WHEN finished_ms < day_ms + 86400000 THEN 1 ELSE 0 END AS finished,
        CASE WHEN finished_ms IS NULL THEN 0 ELSE
            (CASE WHEN finished_ms < day_ms + 86400000 THEN finished_ms ELSE day_ms + 86400000 END) -
            (CASE WHEN started_ms > day_ms THEN started_ms ELSE day_ms END) END AS duration
    FROM slices
), ci AS (
    SELECT day_ms, SUM(started) AS starts, SUM(finished) AS finishes,
        SUM(CASE WHEN finished = 1 AND outcome IN ('interrupted', 'lease_expired', 'deleted') THEN 1 ELSE 0 END) AS interrupted,
        SUM(CASE WHEN executor = 'local' THEN duration ELSE 0 END) AS local_ms,
        SUM(CASE WHEN executor = 'runner' THEN duration ELSE 0 END) AS runner_ms
    FROM clipped GROUP BY day_ms
)
SELECT d.day_ms, s.observed_ms, COALESCE(s.quota_bytes, 0) AS quota_bytes,
    COALESCE(s.git_bytes, 0) AS git_bytes, COALESCE(s.lfs_bytes, 0) AS lfs_bytes,
    COALESCE(s.release_bytes, 0) AS release_bytes, COALESCE(s.artifact_bytes, 0) AS artifact_bytes,
    COALESCE(s.cache_bytes, 0) AS cache_bytes, COALESCE(s.package_bytes, 0) AS package_bytes,
    COALESCE(s.reserved_bytes, 0) AS reserved_bytes,
    CAST(COALESCE(ci.starts, 0) AS BIGINT) AS attempts_started,
    CAST(COALESCE(ci.finishes, 0) AS BIGINT) AS attempts_finished,
    CAST(COALESCE(ci.interrupted, 0) AS BIGINT) AS interrupted_attempts,
    CAST(COALESCE(ci.local_ms, 0) AS BIGINT) AS local_run_ms,
    CAST(COALESCE(ci.runner_ms, 0) AS BIGINT) AS runner_run_ms
FROM days d CROSS JOIN bounds b LEFT JOIN ci ON ci.day_ms = d.day_ms
    LEFT JOIN organization_storage_samples s ON s.org_id = b.org_id AND s.day_ms = d.day_ms
ORDER BY d.day_ms";
