use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
    storage_maintenance::TERMINAL_CI_PIPELINE,
};

#[derive(Clone, Copy)]
pub enum ExpiringScanReport {
    Dependency,
    Sast,
}

impl Store {
    pub async fn prune_scan_report_batch(
        &self,
        kind: ExpiringScanReport,
        cutoff: DateTime<Utc>,
        after: i64,
    ) -> Result<(i64, Option<i64>)> {
        let table = match kind {
            ExpiringScanReport::Dependency => "dependency_reports",
            ExpiringScanReport::Sast => "sast_reports",
        };
        let mut tx = self.begin_storage_transaction().await?;
        let before = cutoff.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        let before = before.trim_end_matches('0').trim_end_matches('.');
        let lock = tx.locking_sql("", " FOR UPDATE OF p, report");
        let sql = format!(
            "DELETE FROM {table} WHERE job_id IN (
                SELECT report.job_id FROM {table} report JOIN jobs j ON j.id = report.job_id
                JOIN pipelines p ON p.id = j.pipeline_id
                WHERE report.job_id > $1 AND rtrim(report.created_at, 'Z') < $2
                  AND substr(report.created_at, length(report.created_at), 1) = 'Z'
                  AND {TERMINAL_CI_PIPELINE}
                ORDER BY report.job_id LIMIT 256{lock}
             ) RETURNING job_id"
        );
        let removed: Vec<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(after)
                .bind(before),
            fetch_all
        )
        .context("prune expired scan reports")?;
        tx.commit().await.context("commit scan report pruning")?;
        Ok((i64::try_from(removed.len())?, removed.into_iter().max()))
    }
}
