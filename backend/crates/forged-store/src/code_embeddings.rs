use std::{collections::BTreeMap, future::Future};

use anyhow::{Context, Result, ensure};
use futures_util::{Stream, TryStreamExt};
use serde::Serialize;

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pipeline_read::VISIBLE_REPOSITORY,
};

pub struct CodeEmbedding {
    pub path: String,
    pub digest: String,
    pub snippet: String,
    pub vector: Vec<f32>,
}

#[derive(Serialize)]
pub struct CodeEmbeddingHit {
    file: String,
    sha256: String,
    snippet: String,
    score: f64,
}

#[derive(sqlx::FromRow)]
struct Candidate {
    file_path: String,
    sha256: String,
    snippet: String,
    vector: Vec<u8>,
}

impl Store {
    pub async fn code_embedding_count(&self, repo: i64, actor: i64, model: &str) -> Result<i64> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT COUNT(*) FROM code_embeddings e JOIN visible_repo r ON e.repo_id = r.id
             WHERE e.model = $3 OR e.model = ''"
        );
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .bind(model)
                    .fetch_one(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .bind(model)
                    .fetch_one(pool)
                    .await
            }
        }
        .context("count repository embeddings")
    }

    pub async fn code_embedding_digests(
        &self,
        repo: i64,
        actor: i64,
        model: &str,
    ) -> Result<BTreeMap<String, String>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT e.file_path, e.sha256 FROM code_embeddings e JOIN visible_repo r ON e.repo_id = r.id
             WHERE e.model = $3 ORDER BY e.file_path LIMIT 10000"
        );
        let rows: Vec<(String, String)> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .bind(model)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .bind(model)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("load repository embedding digests")?;
        Ok(rows.into_iter().collect())
    }

    pub async fn semantic_code_search(
        &self,
        repo: i64,
        actor: i64,
        model: &str,
        vector: &[f32],
        limit: usize,
    ) -> Result<Vec<CodeEmbeddingHit>> {
        ensure!(
            !vector.is_empty() && vector.len() <= 8192,
            "invalid query embedding dimension"
        );
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT e.file_path, e.sha256, e.snippet, e.vector
             FROM code_embeddings e JOIN visible_repo r ON e.repo_id = r.id
             WHERE (e.model = $3 OR e.model = '') AND e.dim = $4 AND length(e.vector) = $5"
        );
        let dimension = vector.len() as i64;
        macro_rules! rows {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .bind(model)
                    .bind(dimension)
                    .bind(dimension * 4)
                    .fetch($pool)
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => rank(rows!(pool), vector, limit).await,
            Pool::Postgres(pool) => rank(rows!(pool), vector, limit).await,
        }
    }

    pub async fn save_code_embeddings(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        model: &str,
        embeddings: &[CodeEmbedding],
        same_tip: impl Future<Output = Result<bool>>,
    ) -> Result<bool, PipelineControlError> {
        let (mut tx, _) = self
            .begin_repository_change(repo, actor, true, false)
            .await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(PipelineControlError::Forbidden);
        }
        let timestamp = now();
        for entry in embeddings {
            let bytes: Vec<_> = entry
                .vector
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            storage_query!(&mut tx, sqlx::query(
                "INSERT INTO code_embeddings (repo_id, file_path, sha256, dim, vector, snippet, updated_at, model)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT(repo_id, file_path) DO UPDATE SET sha256 = excluded.sha256,
                    dim = excluded.dim, vector = excluded.vector, snippet = excluded.snippet,
                    updated_at = excluded.updated_at, model = excluded.model"
            ).bind(repo.id).bind(&entry.path).bind(&entry.digest).bind(entry.vector.len() as i64)
                .bind(bytes).bind(&entry.snippet).bind(&timestamp).bind(model), execute)?;
        }
        if !same_tip.await? {
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }
}

async fn rank(
    mut rows: impl Stream<Item = Result<Candidate, sqlx::Error>> + Unpin,
    query: &[f32],
    limit: usize,
) -> Result<Vec<CodeEmbeddingHit>> {
    let magnitude = query
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt();
    ensure!(
        magnitude.is_finite() && magnitude > 0.,
        "invalid query embedding magnitude"
    );
    let limit = limit.clamp(1, 100);
    let mut hits: Vec<CodeEmbeddingHit> = Vec::with_capacity(limit);
    while let Some(row) = rows.try_next().await.context("read repository embedding")? {
        let mut dot = 0_f64;
        let mut squared = 0_f64;
        for (target, bytes) in query.iter().zip(row.vector.chunks_exact(4)) {
            let value = f64::from(f32::from_le_bytes(
                bytes.try_into().expect("four-byte vector component"),
            ));
            dot += f64::from(*target) * value;
            squared += value * value;
        }
        let score = dot / (magnitude * squared.sqrt());
        if !score.is_finite() {
            continue;
        }
        let index = hits.partition_point(|existing| {
            existing.score > score || (existing.score == score && existing.file < row.file_path)
        });
        if index < limit {
            if hits.len() == limit {
                hits.pop();
            }
            hits.insert(
                index,
                CodeEmbeddingHit {
                    file: row.file_path,
                    sha256: row.sha256,
                    snippet: row.snippet,
                    score,
                },
            );
        }
    }
    Ok(hits)
}
