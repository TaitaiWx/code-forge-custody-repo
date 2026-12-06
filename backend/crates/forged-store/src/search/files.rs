use anyhow::{Context, Result};
use serde::Serialize;

use crate::{Pool, Store, repository_read::VISIBLE_INDEXED_REPOSITORY};

use super::{fts5_query, search_input, ts_query};

#[derive(Serialize, sqlx::FromRow)]
pub struct IndexedCodeHit {
    pub repo_id: i64,
    pub owner: String,
    pub repo: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub path: String,
    pub snippet: String,
}

impl Store {
    pub async fn search_indexed_code(
        &self,
        viewer: Option<i64>,
        input: &str,
        limit: i64,
    ) -> Result<Vec<IndexedCodeHit>> {
        let input = search_input(input)?;
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let viewer = viewer.unwrap_or(0);
        let limit = limit.clamp(1, 100);
        let joins = format!(
            "JOIN repos r ON r.id = f.repo_id JOIN users u ON u.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id
             WHERE f.ref = r.default_branch AND EXISTS ({VISIBLE_INDEXED_REPOSITORY})"
        );
        let hits = match &self.pool {
            Pool::Sqlite(pool) => {
                let query = fts5_query(input);
                let sql = format!(
                    "SELECT CAST(f.repo_id AS BIGINT) AS repo_id, COALESCE(o.name, u.username) AS owner,
                         r.name AS repo, f.ref AS reference, f.path,
                         snippet(file_index, 3, '<<', '>>', '…', 12) AS snippet
                     FROM file_index f {joins} AND file_index MATCH $1
                     ORDER BY rank, f.repo_id, f.path LIMIT $3"
                );
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(query)
                    .bind(viewer)
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                let Some(query) = ts_query(input) else {
                    return Ok(Vec::new());
                };
                let sql = format!(
                    "WITH matches AS (
                         SELECT f.repo_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                                r.name AS repo, f.ref AS reference, f.path, f.content,
                                tq.q, ts_rank(f.fts, tq.q) AS score
                         FROM to_tsquery('simple', $1) AS tq(q)
                         JOIN file_index f ON f.fts @@ tq.q {joins}
                         ORDER BY score DESC, f.repo_id, f.path LIMIT $3
                     )
                     SELECT repo_id, owner, repo, reference, path,
                            ts_headline('simple', content, q,
                                        'StartSel=<<, StopSel=>>, MaxWords=12, MinWords=4, MaxFragments=1')
                              AS snippet
                     FROM matches ORDER BY score DESC, repo_id, path"
                );
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(query)
                    .bind(viewer)
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
        };
        hits.context("search indexed repository files")
    }
}
