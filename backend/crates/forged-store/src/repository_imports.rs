mod destination;
mod queue;

pub use destination::{ImportDestination, ImportPreview};
pub use queue::{ImportAdmission, ImportBatch, ImportedRepository};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat};

use crate::{
    PendingRepository, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

const IMPORT_COLUMNS: &str = "SELECT id, user_id, source_url, target_repo, status, error, created_at, finished_at FROM imports";

#[derive(sqlx::FromRow)]
pub struct RepositoryImport {
    pub id: i64,
    pub user_id: i64,
    pub source_url: String,
    pub target_repo: Option<i64>,
    pub status: String,
    pub error: String,
    pub created_at: String,
    pub finished_at: Option<String>,
}

impl RepositoryImport {
    fn format_timestamps(mut self) -> Self {
        fn seconds(timestamp: &str) -> String {
            DateTime::parse_from_rfc3339(timestamp)
                .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Secs, true))
                .unwrap_or_else(|_| "0001-01-01T00:00:00Z".into())
        }
        self.created_at = seconds(&self.created_at);
        self.finished_at = self.finished_at.as_deref().map(seconds);
        self
    }
}

impl Store {
    pub async fn repository_import(&self, id: i64) -> Result<Option<RepositoryImport>> {
        let sql = format!("{IMPORT_COLUMNS} WHERE id = $1");
        let record: Option<RepositoryImport> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(id)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(id)
                    .fetch_optional(pool)
                    .await?
            }
        };
        Ok(record.map(RepositoryImport::format_timestamps))
    }

    pub async fn repository_imports(&self, actor_id: i64) -> Result<Vec<RepositoryImport>> {
        let sql = format!(
            "{IMPORT_COLUMNS} WHERE user_id = $1 ORDER BY created_at DESC, id DESC LIMIT 30"
        );
        let records: Vec<RepositoryImport> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(actor_id)
                    .fetch_all(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(actor_id)
                    .fetch_all(pool)
                    .await?
            }
        };
        Ok(records
            .into_iter()
            .map(RepositoryImport::format_timestamps)
            .collect())
    }

    pub async fn fail_repository_import(&self, id: i64, actor_id: i64, reason: &str) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE imports SET status = 'failure', error = $3, finished_at = $4
                 WHERE id = $1 AND user_id = $2 AND status = 'running'"
            )
            .bind(id)
            .bind(actor_id)
            .bind(reason)
            .bind(now()),
            execute
        )?;
        tx.commit().await.context("record failed import")
    }
}

impl PendingRepository {
    /// Record the import and the repository in the same commit.
    pub async fn record_import(
        &mut self,
        import_id: i64,
        actor_id: i64,
        branch_count: usize,
    ) -> Result<()> {
        let tx = &mut self.transaction;
        let at = now();
        let source_url: Option<String> = storage_query!(
            &mut *tx,
            sqlx::query_scalar(
                "UPDATE imports SET status = 'success', error = '', finished_at = $3, target_repo = $4
                 WHERE id = $1 AND user_id = $2 AND status = 'running' RETURNING source_url"
            )
            .bind(import_id)
            .bind(actor_id)
            .bind(&at)
            .bind(self.repository.id),
            fetch_optional
        )
        .context("record completed import")?;
        ensure!(
            source_url.is_some(),
            "repository import is no longer active"
        );
        let payload = serde_json::json!({ "source_url": source_url, "branches": branch_count });
        storage_query!(
            tx,
            sqlx::query(
                "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
                 VALUES ($1, $2, 'repo.imported', $3, $4)"
            )
            .bind(self.repository.id)
            .bind(actor_id)
            .bind(payload.to_string())
            .bind(at),
            execute
        )
        .context("record repository import activity")?;
        Ok(())
    }
}
