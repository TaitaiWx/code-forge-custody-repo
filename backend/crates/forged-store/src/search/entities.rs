use anyhow::{Context, Result};
use serde::Serialize;

use crate::{Pool, Store, repository_read::VISIBLE_ENTITY_REPOSITORY};

use super::{fts5_query, search_input, ts_query};

#[derive(Serialize, sqlx::FromRow)]
pub struct EntityHit {
    pub kind: String,
    pub id: i64,
    pub name: String,
    pub description: String,
}

impl Store {
    pub async fn search_entities(
        &self,
        viewer: Option<i64>,
        input: &str,
    ) -> Result<Vec<EntityHit>> {
        let input = search_input(input)?;
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let viewer = viewer.unwrap_or(0);
        let columns = "e.kind, CAST(e.id AS BIGINT) AS id, e.name, e.description";
        // Match live records before limiting results. Legacy writers sometimes
        // indexed private email addresses or represented organizations as users.
        let scope = format!(
            "LEFT JOIN users u ON e.kind = 'user' AND u.id = e.id
             WHERE ((e.kind = 'repo' AND EXISTS ({VISIBLE_ENTITY_REPOSITORY}))
                    OR (e.kind = 'user' AND u.deleted_at = '' AND u.retired_at = ''
                        AND e.name = CAST(u.username AS TEXT) AND e.description = ''))"
        );
        let hits = match &self.pool {
            Pool::Sqlite(pool) => {
                let sql = format!(
                    "SELECT {columns} FROM entity_index e {scope}
                     AND entity_index MATCH $1 ORDER BY rank, e.kind, e.id LIMIT 20"
                );
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(fts5_query(input))
                    .bind(viewer)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                let Some(query) = ts_query(input) else {
                    return Ok(Vec::new());
                };
                let sql = format!(
                    "SELECT {columns} FROM to_tsquery('simple', $1) AS tq(q)
                     JOIN entity_index e ON e.fts @@ tq.q {scope}
                     ORDER BY ts_rank(e.fts, tq.q) DESC, e.kind, e.id LIMIT 20"
                );
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(query)
                    .bind(viewer)
                    .fetch_all(pool)
                    .await
            }
        };
        hits.context("search repository and user names")
    }
}
