use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use crate::{
    PendingRepositoryDeletion, Pool, Store, TrashedRepository,
    lfs_write::{UploadTransaction, storage_query},
    repository_wiki::wiki_path_claimed_in,
};

#[derive(Clone, Copy)]
pub enum TrashResource {
    Repository,
    Package,
    Account,
}

impl TrashResource {
    fn table(self) -> &'static str {
        match self {
            Self::Repository => "repos",
            Self::Package => "packages",
            Self::Account => "users",
        }
    }
}

pub(crate) fn expired(deleted_at: &str, cutoff: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(deleted_at).is_ok_and(|timestamp| timestamp < cutoff)
}

impl Store {
    pub async fn expired_trash_candidates(
        &self,
        resource: TrashResource,
        after: i64,
        cutoff: DateTime<Utc>,
    ) -> Result<Vec<i64>> {
        // Existing writers use UTC with varying fractional precision. The SQL
        // is a prefilter and every removal checks the timestamp again.
        let table = resource.table();
        let additional = match resource {
            TrashResource::Account => "AND retired_at = ''",
            TrashResource::Repository | TrashResource::Package => "",
        };
        let sql = format!(
            "SELECT id FROM {table} WHERE id > $1 AND deleted_at <> ''
                AND rtrim(deleted_at, 'Z') < $2 {additional} ORDER BY id LIMIT 128"
        );
        let before = cutoff.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(after)
                    .bind(before)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(after)
                    .bind(before)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list expired trash candidates")
    }

    /// The caller holds the repository's policy and location locks through commit.
    pub async fn prepare_repository_purge(
        &self,
        id: i64,
        cutoff: DateTime<Utc>,
    ) -> Result<Option<(TrashedRepository, PendingRepositoryDeletion)>> {
        let mut tx = self.begin_storage_transaction().await?;
        let statement = tx.locking_sql(
            "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name, r.deleted_at
             FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
             WHERE r.id = $1",
            "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name, r.deleted_at
             FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
             WHERE r.id = $1 FOR UPDATE OF r",
        );
        let row: Option<(String, String, String)> =
            storage_query!(&mut tx, sqlx::query_as(statement).bind(id), fetch_optional)?;
        let Some((owner, name, _)) = row.filter(|(_, _, at)| expired(at, cutoff)) else {
            return Ok(None);
        };
        let park_wiki = !wiki_path_claimed_in(&mut tx, &owner, &name).await?;
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM repos WHERE id = $1").bind(id),
            execute
        )?;
        let repo = TrashedRepository { id, owner, name };
        Ok(Some((repo, PendingRepositoryDeletion::new(tx, park_wiki))))
    }

    pub async fn purge_expired_package(&self, id: i64, cutoff: DateTime<Utc>) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = tx.locking_sql(
            "SELECT deleted_at FROM packages WHERE id = $1",
            "SELECT deleted_at FROM packages WHERE id = $1 FOR UPDATE",
        );
        let removed_at: Option<String> =
            storage_query!(&mut tx, sqlx::query_scalar(sql).bind(id), fetch_optional)?;
        if !removed_at.is_some_and(|at| expired(&at, cutoff)) {
            return Ok(false);
        }
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM packages WHERE id = $1").bind(id),
            execute
        )?;
        tx.commit().await.context("commit expired package purge")?;
        Ok(true)
    }
}
