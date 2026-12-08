use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
};

impl Store {
    /// Prune a bounded batch of expired lines from terminal jobs. Retaining
    /// active job logs preserves the runner's next sequence number.
    pub async fn prune_job_log_batch(
        &self,
        cutoff: DateTime<Utc>,
        (job, sequence): (i64, i64),
    ) -> Result<(i64, Option<(i64, i64)>)> {
        let mut tx = self.begin_storage_transaction().await?;
        // Stored timestamps have variable fractional-second precision;
        // comparing UTC text without the `Z` suffix keeps whole seconds ordered.
        let before = cutoff.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        let before = before.trim_end_matches('0').trim_end_matches('.');
        let select = "SELECT l.job_id, l.seq FROM job_logs l
                      JOIN jobs j ON j.id = l.job_id
                      WHERE (l.job_id, l.seq) > ($1, $2)
                        AND j.status IN ('success', 'failure', 'canceled')
                        AND substr(l.timestamp, length(l.timestamp), 1) = 'Z'
                        AND rtrim(l.timestamp, 'Z') < $3
                      ORDER BY l.job_id, l.seq LIMIT 2048";
        let lock = tx.locking_sql("", " FOR UPDATE OF j");
        let sql = format!(
            "DELETE FROM job_logs WHERE (job_id, seq) IN ({select}{lock})
             RETURNING job_id, seq"
        );
        let removed: Vec<(i64, i64)> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(job)
                .bind(sequence)
                .bind(before),
            fetch_all
        )
        .context("prune expired CI log batch")?;
        tx.commit().await.context("commit expired CI log batch")?;
        Ok((i64::try_from(removed.len())?, removed.into_iter().max()))
    }
}
