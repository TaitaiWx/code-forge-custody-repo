use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    Pool, Store,
    pull_requests::seconds,
    repository_topics::{PUBLIC_REPOSITORY_FILTER, PUBLIC_REPOSITORY_JOINS},
};

#[derive(Serialize)]
pub struct DiscoveredRepository {
    owner: String,
    name: String,
    description: String,
    stars: i64,
    #[serde(serialize_with = "seconds")]
    updated_at: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    topics: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    license: String,
}

#[derive(sqlx::FromRow)]
struct DiscoveryRow {
    id: i64,
    owner: String,
    name: String,
    description: String,
    stars: i64,
    updated_at: String,
    topic: Option<String>,
    license: String,
}

impl Store {
    pub async fn discover_public_repositories(
        &self,
        sort_by_stars: bool,
        limit: i64,
    ) -> Result<Vec<DiscoveredRepository>> {
        let limit = if (1..=100).contains(&limit) {
            limit
        } else {
            30
        };
        let columns = "r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                       r.name, r.description, r.updated_at, r.license_spdx AS license";
        let rank_order = if sort_by_stars { "stars DESC," } else { "" };
        // Limit by repository before joining topics. Recent results only
        // count stars for the selected page. Both sorts use one snapshot.
        let (candidate_columns, ranked_star_count) = if sort_by_stars {
            (
                ", (SELECT COUNT(*) FROM stars s WHERE s.repo_id = r.id) AS stars",
                "c.stars",
            )
        } else {
            ("", "(SELECT COUNT(*) FROM stars s WHERE s.repo_id = c.id)")
        };
        let sql = format!(
            "WITH candidates AS (
                 SELECT {columns}{candidate_columns}
                 FROM repos r {PUBLIC_REPOSITORY_JOINS}
                 WHERE {PUBLIC_REPOSITORY_FILTER} AND r.is_archived = 0
                 ORDER BY {rank_order} r.updated_at DESC, r.id DESC LIMIT $1
             ), ranked AS (
                 SELECT c.*, {ranked_star_count} AS star_count FROM candidates c
             )
             SELECT c.id, c.owner, c.name, c.description, c.star_count AS stars,
                    c.updated_at, t.topic, c.license
             FROM ranked c LEFT JOIN repo_topics t ON t.repo_id = c.id
             ORDER BY {rank_order} c.updated_at DESC, c.id DESC, t.topic"
        );
        let rows: Vec<DiscoveryRow> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("discover public repositories")?;

        let mut results: Vec<DiscoveredRepository> = Vec::new();
        let mut last_id = None;
        for row in rows {
            if last_id == Some(row.id)
                && let Some(repo) = results.last_mut()
            {
                repo.topics.extend(row.topic);
                continue;
            }
            last_id = Some(row.id);
            results.push(DiscoveredRepository {
                owner: row.owner,
                name: row.name,
                description: row.description,
                stars: row.stars,
                updated_at: row.updated_at,
                topics: row.topic.into_iter().collect(),
                license: row.license,
            });
        }
        Ok(results)
    }
}
