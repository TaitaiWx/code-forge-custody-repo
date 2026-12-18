use anyhow::{Context, Result};

use crate::{
    Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

impl Store {
    pub async fn repository_size(&self, repo_id: i64) -> Result<Option<i64>> {
        let sql = "SELECT size_bytes FROM repos WHERE id = $1 AND deleted_at = ''";
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sql)
                    .bind(repo_id)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sql)
                    .bind(repo_id)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("load recorded repository size")
    }

    pub async fn reconcile_repository_size(
        &self,
        repo_id: i64,
        baseline: i64,
        bytes: i64,
    ) -> Result<bool> {
        if bytes == baseline {
            return Ok(true);
        }
        if matches!(self.pool, Pool::Postgres(_)) {
            for delay in [25, 100, 400] {
                if self
                    .try_reconcile_repository_size(repo_id, baseline, bytes, true)
                    .await?
                {
                    return Ok(true);
                }
                if self.repository_size(repo_id).await? != Some(baseline) {
                    return Ok(false);
                }
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
        }
        self.try_reconcile_repository_size(repo_id, baseline, bytes, false)
            .await
    }

    pub(crate) async fn try_reconcile_repository_size(
        &self,
        repo_id: i64,
        baseline: i64,
        bytes: i64,
        skip_locked: bool,
    ) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = if skip_locked {
            "UPDATE repos SET size_bytes = $1 WHERE id = (
                SELECT id FROM repos WHERE id = $2 AND size_bytes = $3 AND deleted_at = ''
                FOR NO KEY UPDATE SKIP LOCKED
            ) RETURNING id"
        } else {
            "UPDATE repos SET size_bytes = $1 WHERE id = $2 AND size_bytes = $3
                AND deleted_at = '' RETURNING id"
        };
        let updated = storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(sql)
                .bind(bytes)
                .bind(repo_id)
                .bind(baseline),
            fetch_optional
        )?;
        tx.commit()
            .await
            .context("record measured repository size")?;
        Ok(updated.is_some())
    }

    pub async fn latest_repository_id(&self) -> Result<i64> {
        let sql = "SELECT COALESCE(MAX(id), 0) FROM repos";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
            Pool::Postgres(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
        }
        .context("read latest repository ID")
    }

    pub async fn record_push_fsck(
        &self,
        repo_id: i64,
        started_at: &str,
        ok: bool,
        note: &str,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let finished_at = now();
        storage_query!(
            &mut tx,
            sqlx::query("INSERT INTO repo_health (repo_id, last_fsck_at, last_fsck_ok, last_fsck_msg, needs_attention)
                VALUES ($1, $2, $3, $4, $5)
                ON CONFLICT(repo_id) DO UPDATE SET last_fsck_at = excluded.last_fsck_at,
                    last_fsck_ok = excluded.last_fsck_ok, last_fsck_msg = excluded.last_fsck_msg,
                    needs_attention = excluded.needs_attention")
                .bind(repo_id)
                .bind(&finished_at)
                .bind(i64::from(ok))
                .bind(note)
                .bind(i64::from(!ok)),
            execute
        )?;
        storage_query!(
            &mut tx,
            sqlx::query("INSERT INTO storage_jobs (kind, started_at, finished_at, status, items_seen, items_acted, notes)
                VALUES ('fsck', $1, $2, $3, 1, 0, $4)")
                .bind(started_at)
                .bind(&finished_at)
                .bind(if ok { "ok" } else { "failed" })
                .bind(note),
            execute
        )?;
        tx.commit()
            .await
            .context("record repository integrity check")
    }
}
