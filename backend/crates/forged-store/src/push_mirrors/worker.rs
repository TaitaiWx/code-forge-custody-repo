use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

use super::{PushMirror, PushMirrorConfig, PushMirrorSource, PushMirrorWork};
use crate::{
    Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(sqlx::FromRow)]
struct StoredPushMirror {
    id: i64,
    repo_id: i64,
    #[sqlx(flatten)]
    config: PushMirrorConfig,
    due_at_ms: i64,
    requested_generation: i64,
    failures: i64,
    synced_refs: String,
}

impl TryFrom<StoredPushMirror> for PushMirror {
    type Error = anyhow::Error;

    fn try_from(row: StoredPushMirror) -> Result<Self> {
        let synced_refs = serde_json::from_str::<Option<_>>(&row.synced_refs)
            .context("read push mirror checkpoint")?
            .unwrap_or_default();
        Ok(Self {
            id: row.id,
            repo_id: row.repo_id,
            config: row.config,
            next_run_at_ms: row.due_at_ms,
            generation: row.requested_generation,
            failures: row.failures,
            synced_refs,
        })
    }
}

macro_rules! query {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

impl Store {
    /// Record one scheduling receipt independently of other effects of the Git event.
    pub async fn schedule_push_mirrors(
        &self,
        repo_id: i64,
        event_id: &str,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let scheduled: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO push_mirror_event_receipts (repo_id, event_id)
                 SELECT $1, $2 WHERE EXISTS (
                    SELECT 1 FROM repo_push_mirrors WHERE repo_id = $1 AND enabled = 1
                 ) ON CONFLICT(repo_id, event_id) DO NOTHING RETURNING repo_id"
            )
            .bind(repo_id)
            .bind(event_id),
            fetch_optional
        )
        .context("reserve push mirror scheduling receipt")?;
        if scheduled.is_some() {
            let due = at.timestamp_millis() + 2_000;
            storage_query!(
                &mut tx,
                sqlx::query(
                    "UPDATE repo_push_mirrors SET requested_generation = requested_generation + 1,
                        due_at_ms = CASE WHEN status IN ('success', 'diverged')
                            AND requested_generation = completed_generation AND due_at_ms > $1
                            THEN $1 ELSE due_at_ms END,
                        status = CASE WHEN status IN ('success', 'diverged') THEN 'pending' ELSE status END,
                        last_push_event = $2
                     WHERE repo_id = $3 AND enabled = 1 AND last_push_event <> $2"
                )
                .bind(due)
                .bind(event_id)
                .bind(repo_id),
                execute
            )
            .context("schedule push mirrors")?;
        }
        tx.commit().await.context("commit push mirror scheduling")?;
        Ok(())
    }

    /// Internal configuration for callers holding the repository location lock.
    /// Refresh it under the mirror lock before applying settings or synchronizing.
    pub async fn get_push_mirror(&self, repo_id: i64, id: i64) -> Result<Option<PushMirror>> {
        let row: Option<StoredPushMirror> = query!(
            self,
            sqlx::query_as(
                "SELECT id, repo_id, url, username, credential, enabled <> 0 AS enabled,
                        prune_deleted <> 0 AS prune_deleted, overwrite_diverged <> 0 AS overwrite_diverged,
                        due_at_ms,
                        requested_generation, CAST(failures AS BIGINT) AS failures, synced_refs
                 FROM repo_push_mirrors WHERE repo_id = $1 AND id = $2"
            )
            .bind(repo_id)
            .bind(id),
            fetch_optional
        )
        .context("load push mirror configuration")?;
        row.map(PushMirror::try_from).transpose()
    }

    pub async fn due_push_mirrors(&self, now_ms: i64, limit: i64) -> Result<Vec<PushMirrorWork>> {
        query!(
            self,
            sqlx::query_as(
                "SELECT m.id, m.repo_id FROM repo_push_mirrors m JOIN repos r ON r.id = m.repo_id
                 WHERE m.enabled = 1 AND m.due_at_ms <= $1 AND r.deleted_at = '' AND r.is_archived = 0
                 ORDER BY m.due_at_ms, m.id LIMIT $2"
            )
            .bind(now_ms)
            .bind(limit),
            fetch_all
        )
        .context("list due push mirrors")
    }

    /// Resolve the current Git location and the account whose mirror lock applies.
    pub async fn push_mirror_source(&self, repo_id: i64) -> Result<Option<PushMirrorSource>> {
        let mut source: Option<PushMirrorSource> = query!(
            self,
            sqlx::query_as(
                "SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
                        r.name, r.description, r.is_private <> 0 AS is_private,
                        r.is_archived <> 0 AS is_archived, r.wiki_enabled <> 0 AS wiki_enabled,
                        r.parent_id, r.default_branch, r.updated_at, FALSE AS can_write,
                        CASE WHEN r.org_id IS NULL THEN r.owner_id END AS personal_owner_id
                 FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
                 WHERE r.id = $1 AND r.deleted_at = '' AND r.is_archived = 0
                   AND (r.org_id IS NOT NULL OR (u.id > 0 AND u.deleted_at = '' AND u.retired_at = ''))"
            )
            .bind(repo_id),
            fetch_optional
        )
        .context("resolve push mirror source")?;
        if let Some(source) = &mut source {
            source.repository.normalize_updated_at();
        }
        Ok(source)
    }

    /// The due time remains in place so another worker can recover an interrupted run.
    pub async fn start_push_mirror(&self, id: i64) -> Result<()> {
        self.require_write_access()?;
        let id: Option<i64> = query!(
            self,
            sqlx::query_scalar(
                "UPDATE repo_push_mirrors SET status = 'running', last_started_at = $2
                 WHERE id = $1 AND enabled = 1 RETURNING id"
            )
            .bind(id)
            .bind(now()),
            fetch_optional
        )
        .context("start push mirror synchronization")?;
        id.context("push mirror unavailable")?;
        Ok(())
    }

    /// The worker saves refs after observing or publishing them, while holding the mirror lock.
    pub async fn save_push_mirror_refs(
        &self,
        id: i64,
        refs: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.require_write_access()?;
        let checkpoint = serde_json::to_string(refs).context("encode push mirror checkpoint")?;
        let id: Option<i64> = query!(
            self,
            sqlx::query_scalar(
                "UPDATE repo_push_mirrors SET synced_refs = $2 WHERE id = $1 RETURNING id"
            )
            .bind(id)
            .bind(&checkpoint),
            fetch_optional
        )
        .context("save push mirror checkpoint")?;
        id.context("push mirror unavailable")?;
        Ok(())
    }

    pub async fn finish_push_mirror(
        &self,
        mirror: &PushMirror,
        status: &str,
        reason: &str,
        next_ms: i64,
    ) -> Result<()> {
        self.require_write_access()?;
        // A push event can advance the generation while synchronization runs.
        // Keep any newer generation due after a successful or diverged result.
        let id: Option<i64> = query!(
            self,
            sqlx::query_scalar(
                "UPDATE repo_push_mirrors SET
                    status = CASE WHEN requested_generation > $2 AND $3 IN ('success', 'diverged')
                        THEN 'pending' ELSE $3 END,
                    last_error = $4, last_success_at = CASE WHEN $3 = 'success' THEN $5 ELSE last_success_at END,
                    failures = CASE WHEN $3 = 'success' THEN 0 ELSE failures + 1 END,
                    completed_generation = $2,
                    due_at_ms = CASE WHEN requested_generation > $2 AND $3 IN ('success', 'diverged')
                        THEN 0 ELSE CAST($6 AS BIGINT) END
                 WHERE id = $1 AND repo_id = $7 AND enabled = 1 RETURNING id"
            )
            .bind(mirror.id)
            .bind(mirror.generation)
            .bind(status)
            .bind(reason)
            .bind(now())
            .bind(next_ms)
            .bind(mirror.repo_id),
            fetch_optional
        )
        .context("finish push mirror synchronization")?;
        id.context("push mirror unavailable")?;
        Ok(())
    }
}
