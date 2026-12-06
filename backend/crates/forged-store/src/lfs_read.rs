use crate::{Pool, Store};
use anyhow::{Context, Result};
use sqlx::QueryBuilder;
use std::collections::HashMap;

#[derive(sqlx::FromRow)]
pub struct LfsObject {
    pub size: i64,
    pub location: String,
}

impl Store {
    pub async fn lfs_object(&self, repo_id: i64, oid: &str) -> Result<Option<LfsObject>> {
        let sql = "SELECT size, blob_path AS location
                   FROM lfs_objects WHERE repo_id = $1 AND oid = $2";
        let result = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(repo_id)
                    .bind(oid)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(repo_id)
                    .bind(oid)
                    .fetch_optional(pool)
                    .await
            }
        };
        result.context("load LFS object metadata")
    }

    pub async fn lfs_objects(
        &self,
        repo_id: i64,
        oids: &[&str],
    ) -> Result<HashMap<String, LfsObject>> {
        let mut objects = HashMap::new();
        macro_rules! fetch {
            ($pool:ident, $chunk:ident) => {{
                let mut query = QueryBuilder::new(
                    "SELECT oid, size, blob_path
                     FROM lfs_objects WHERE repo_id = ",
                );
                query.push_bind(repo_id).push(" AND oid IN (");
                let mut list = query.separated(", ");
                for oid in $chunk {
                    list.push_bind(*oid);
                }
                list.push_unseparated(")");
                query
                    .build_query_as()
                    .persistent(false)
                    .fetch_all($pool)
                    .await
            }};
        }
        // Keep variable counts below SQLite's limit even for large batches.
        for chunk in oids.chunks(500) {
            let rows: Vec<(String, i64, String)> = match &self.pool {
                Pool::Sqlite(pool) => fetch!(pool, chunk),
                Pool::Postgres(pool) => fetch!(pool, chunk),
            }
            .context("load LFS batch metadata")?;
            objects.extend(
                rows.into_iter()
                    .map(|(oid, size, location)| (oid, LfsObject { size, location })),
            );
        }
        Ok(objects)
    }
}
