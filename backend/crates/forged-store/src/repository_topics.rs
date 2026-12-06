use std::collections::BTreeSet;

use anyhow::{Context, Result};
use chrono::DateTime;
use serde::{Serialize, Serializer};

use crate::{
    AccountCredential, CiRequestContext, Pool, PullRequestError, ReadableRepository, Store,
    lfs_write::{UploadTransaction, storage_query},
    repository_protections::audit_repository_change,
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};

// The owner ID of an organization repository identifies its original creator.
pub(crate) const PUBLIC_REPOSITORY_JOINS: &str = "
    JOIN users u ON u.id = r.owner_id
    LEFT JOIN orgs o ON o.id = r.org_id";
pub(crate) const PUBLIC_REPOSITORY_FILTER: &str = "r.is_private = 0 AND r.deleted_at = ''
    AND (o.id IS NOT NULL OR (r.org_id IS NULL AND u.deleted_at = '' AND u.retired_at = ''))";

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryTopicCount {
    topic: String,
    count: i64,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryTopicMatch {
    id: i64,
    owner: String,
    name: String,
    description: String,
    #[serde(serialize_with = "serialize_timestamp")]
    updated_at: String,
}

impl Store {
    pub async fn repository_topics(
        &self,
        repo_id: i64,
        actor_id: Option<i64>,
    ) -> Result<Option<Vec<String>>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT t.topic FROM visible_repo r
             LEFT JOIN repo_topics t ON t.repo_id = r.id ORDER BY t.topic"
        );
        let actor_id = actor_id.unwrap_or(0);
        let rows: Vec<Option<String>> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo_id)
                    .bind(actor_id)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo_id)
                    .bind(actor_id)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("read repository topics")?;
        Ok((!rows.is_empty()).then(|| rows.into_iter().flatten().collect()))
    }

    pub async fn set_repository_topics<'a>(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        topics: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<String>, PullRequestError> {
        let topics = canonical_topics(topics);
        // Metadata edits use the repository's write roles even after archival.
        let (mut tx, can_write) = self
            .begin_repository_discussion(repo, request.actor, credential, true)
            .await?;
        if !can_write {
            return Err(PullRequestError::Forbidden);
        }
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM repo_topics WHERE repo_id = $1").bind(repo.id),
            execute
        )
        .context("clear repository topics")?;
        for topic in &topics {
            storage_query!(
                &mut tx,
                sqlx::query("INSERT INTO repo_topics (repo_id, topic) VALUES ($1, $2)")
                    .bind(repo.id)
                    .bind(topic),
                execute
            )
            .context("insert repository topic")?;
        }
        let topics: Vec<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT topic FROM repo_topics WHERE repo_id = $1 ORDER BY topic")
                .bind(repo.id),
            fetch_all
        )
        .context("read saved repository topics")?;
        let detail = serde_json::json!({"topics": &topics, "actor": &request.actor.username});
        audit_repository_change(&mut tx, repo, request, "repo.topics.set", detail).await?;
        tx.commit().await.context("commit repository topics")?;
        Ok(topics)
    }

    pub async fn popular_repository_topics(&self, limit: i64) -> Result<Vec<RepositoryTopicCount>> {
        let limit = bounded_limit(limit, 30);
        let sql = format!(
            "SELECT t.topic, COUNT(*) AS count
             FROM repo_topics t JOIN repos r ON r.id = t.repo_id {PUBLIC_REPOSITORY_JOINS}
             WHERE {PUBLIC_REPOSITORY_FILTER}
             GROUP BY t.topic ORDER BY count DESC, t.topic LIMIT $1"
        );
        match &self.pool {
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
        .context("list popular repository topics")
    }

    pub async fn public_repositories_by_topic(
        &self,
        topic: &str,
        limit: i64,
    ) -> Result<Vec<RepositoryTopicMatch>> {
        let topic = lowercase_topic(topic);
        let limit = bounded_limit(limit, 50);
        let sql = format!(
            "SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                    r.name, r.description, r.updated_at
             FROM repo_topics t JOIN repos r ON r.id = t.repo_id {PUBLIC_REPOSITORY_JOINS}
             WHERE {PUBLIC_REPOSITORY_FILTER} AND t.topic = $1
             ORDER BY r.updated_at DESC, r.id DESC LIMIT $2"
        );
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&topic)
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&topic)
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list public repositories by topic")
    }
}

fn bounded_limit(limit: i64, fallback: i64) -> i64 {
    if (1..=200).contains(&limit) {
        limit
    } else {
        fallback
    }
}

fn lowercase_topic(topic: &str) -> String {
    topic.trim().chars().flat_map(char::to_lowercase).collect()
}

fn canonical_topics<'a>(topics: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut clean = BTreeSet::new();
    for topic in topics {
        let topic: String = lowercase_topic(topic)
            .chars()
            .filter(|&character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '.')
            })
            .collect();
        if (1..=50).contains(&topic.len()) {
            clean.insert(topic);
            if clean.len() == 20 {
                break;
            }
        }
    }
    clean.into_iter().collect()
}

fn serialize_timestamp<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let timestamp = DateTime::parse_from_rfc3339(value).map(|time| {
        let seconds = time.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        let offset = time.format("%:z").to_string();
        let suffix = if offset == "+00:00" { "Z" } else { &offset };
        format!(
            "{}{suffix}",
            seconds.trim_end_matches('0').trim_end_matches('.')
        )
    });
    serializer.serialize_str(timestamp.as_deref().unwrap_or("0001-01-01T00:00:00Z"))
}
