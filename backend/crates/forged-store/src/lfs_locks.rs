use crate::{Pool, Store, catalog::for_pool};
use anyhow::Result;
use jiff::Timestamp;

#[derive(sqlx::FromRow)]
pub struct LfsLock {
    pub id: i64,
    pub path: String,
    pub owner_id: i64,
    pub name: String,
    pub locked_at: String,
}

impl Store {
    pub async fn lfs_locks(
        &self,
        repo: i64,
        after: i64,
        limit: i64,
        path: Option<&str>,
        id: Option<i64>,
    ) -> Result<Vec<LfsLock>> {
        Ok(for_pool!(self, |pool| sqlx::query_as(
            "SELECT l.id,l.path,l.owner_id,CAST(u.username AS TEXT) AS name,l.locked_at
             FROM lfs_locks l JOIN users u ON u.id=l.owner_id WHERE l.repo_id=$1 AND l.id>$2
             AND (CAST($3 AS TEXT) IS NULL OR l.path=$3)
             AND (CAST($4 AS BIGINT) IS NULL OR l.id=$4) ORDER BY l.id LIMIT $5"
        )
        .bind(repo)
        .bind(after)
        .bind(path)
        .bind(id)
        .bind(limit)
        .fetch_all(pool)
        .await)?)
    }

    pub async fn lock_lfs_path(
        &self,
        repo: i64,
        owner: i64,
        path: &str,
    ) -> Result<Option<(i64, String)>> {
        Ok(for_pool!(self, |pool| sqlx::query_as(
            "INSERT INTO lfs_locks(repo_id,path,owner_id,locked_at) VALUES ($1,$2,$3,$4)
             ON CONFLICT(repo_id,path) DO NOTHING RETURNING id,locked_at"
        )
        .bind(repo)
        .bind(path)
        .bind(owner)
        .bind(Timestamp::now().to_string())
        .fetch_optional(pool)
        .await)?)
    }

    pub async fn unlock_lfs_path(&self, repo: i64, lock: &LfsLock) -> Result<bool> {
        Ok(for_pool!(self, |pool| sqlx::query(
            "DELETE FROM lfs_locks WHERE repo_id=$1 AND id=$2 AND owner_id=$3"
        )
        .bind(repo)
        .bind(lock.id)
        .bind(lock.owner_id)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1))?)
    }
}
