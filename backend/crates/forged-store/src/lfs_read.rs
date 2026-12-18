use crate::{Pool, Store};
use anyhow::{Context, Result};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, sqlx::FromRow)]
pub struct LfsObject {
    pub id: i64,
    pub size: i64,
    pub location: String,
}

type Metadata = HashMap<String, LfsObject>;
pub(super) type PendingObjects =
    forged_concurrency::InFlight<i64, String, Arc<Metadata>, sqlx::Error>;

pub(super) const OBJECT_SQL: &str = "SELECT id, size, blob_path AS location
                   FROM lfs_objects WHERE repo_id = $1 AND oid = $2";

macro_rules! metadata {
    ($store:expr, $conn:expr, $repo:expr, $oids:expr) => {{
        let (requested, input) = $store.requested_values("$2", $oids)?;
        let sql = format!(
            "SELECT oid, id, size, blob_path FROM lfs_objects
            WHERE repo_id = $1 AND oid IN (SELECT value FROM {requested})"
        );
        let rows: Vec<(String, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind($repo)
            .bind(input)
            .fetch_all($conn)
            .await?;
        rows.into_iter()
            .map(|(oid, id, size, location)| (oid, LfsObject { id, size, location }))
            .collect::<Metadata>()
    }};
}

impl Store {
    pub async fn lfs_object(&self, repo_id: i64, oid: &str) -> Result<Option<LfsObject>> {
        let pool = match &self.pool {
            Pool::Postgres(pool) => {
                return sqlx::query_as(OBJECT_SQL)
                    .bind(repo_id)
                    .bind(oid)
                    .fetch_optional(pool)
                    .await
                    .context("load LFS object metadata");
            }
            Pool::Sqlite(pool) => pool,
        };
        let objects = self
            .pending_reads
            .lfs
            .execute(
                repo_id,
                oid.to_owned(),
                pool.acquire(),
                |mut conn, oids| async move {
                    Ok(Arc::new(metadata!(self, &mut *conn, repo_id, &oids)))
                },
            )
            .await
            .context("load LFS object metadata")?;
        Ok(objects.get(oid).cloned())
    }

    pub async fn lfs_objects(&self, repo_id: i64, oids: &[&str]) -> Result<Metadata> {
        if oids.is_empty() {
            return Ok(Metadata::new());
        }
        Ok(match &self.pool {
            Pool::Sqlite(pool) => metadata!(self, pool, repo_id, oids),
            Pool::Postgres(pool) => metadata!(self, pool, repo_id, oids),
        })
    }
}
