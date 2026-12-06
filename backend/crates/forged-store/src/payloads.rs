use crate::{
    Pool, Store,
    object_migration::{ci_artifact_keys, release_asset_keys},
};
use anyhow::{Context, Result};

#[derive(sqlx::FromRow)]
pub struct ReleaseAsset {
    pub id: Option<i64>,
    release_id: i64,
    pub name: String,
    pub size: i64,
    pub content_type: String,
    pub location: String,
}

impl ReleaseAsset {
    pub fn keys(&self) -> Option<(String, String)> {
        release_asset_keys(self.release_id, &self.location)
    }
}

#[derive(sqlx::FromRow)]
pub struct ArtifactDownload {
    pub id: i64,
    pipeline_id: i64,
    job_id: i64,
    pub name: String,
    pub size: i64,
    pub location: String,
    pub can_read: bool,
}

impl ArtifactDownload {
    pub fn keys(&self) -> Option<(String, String)> {
        ci_artifact_keys(self.pipeline_id, self.job_id, &self.location)
    }
}

#[derive(sqlx::FromRow)]
pub struct ArtifactListItem {
    pub id: i64,
    pub name: String,
    pub size: i64,
    pub job_id: i64,
    pub created_at: String,
}

impl Store {
    /// A release without the named asset is returned with a null asset ID.
    pub async fn release_asset(
        &self,
        repo_id: i64,
        tag: &str,
        filename: &str,
    ) -> Result<Option<ReleaseAsset>> {
        let sql = "SELECT a.id, rel.id AS release_id, COALESCE(a.name, '') AS name,
                          COALESCE(a.size_bytes, 0) AS size, COALESCE(a.content_type, '') AS content_type,
                          COALESCE(a.storage_path, '') AS location
                   FROM releases rel JOIN repos r ON r.id = rel.repo_id
                   LEFT JOIN release_assets a ON a.release_id = rel.id AND a.name = $3
                   WHERE rel.repo_id = $1 AND rel.tag = $2 AND r.deleted_at = ''
                   ORDER BY a.id LIMIT 1";
        macro_rules! load {
            ($pool:expr) => {
                sqlx::query_as(sql)
                    .bind(repo_id)
                    .bind(tag)
                    .bind(filename)
                    .fetch_optional($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => load!(pool),
            Pool::Postgres(pool) => load!(pool),
        }
        .context("load release asset metadata")
    }

    pub async fn artifact_download(
        &self,
        id: i64,
        actor: Option<i64>,
    ) -> Result<Option<ArtifactDownload>> {
        // The download URL only contains an artifact ID. Check the repository
        // reached through its pipeline and resolve access in the same snapshot.
        let sql = "SELECT a.id, a.pipeline_id, a.job_id, a.name, a.size_bytes AS size,
                          a.storage_path AS location,
                          (r.is_private = 0 OR COALESCE(viewer.is_admin <> 0, FALSE)
                           OR (r.org_id IS NULL AND COALESCE(r.owner_id = viewer.id, FALSE))
                           OR EXISTS (SELECT 1 FROM org_members m
                                      WHERE m.org_id = r.org_id AND m.user_id = viewer.id AND m.role <> '')
                           OR EXISTS (SELECT 1 FROM repo_collaborators c
                                      WHERE c.repo_id = r.id AND c.user_id = viewer.id)) AS can_read
                   FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id
                   JOIN repos r ON r.id = p.repo_id
                   LEFT JOIN users viewer ON viewer.id = $2 AND viewer.id > 0
                          AND viewer.deleted_at = '' AND viewer.retired_at = ''
                   WHERE a.id = $1 AND r.deleted_at = ''";
        macro_rules! load {
            ($pool:expr) => {
                sqlx::query_as(sql)
                    .bind(id)
                    .bind(actor)
                    .fetch_optional($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => load!(pool),
            Pool::Postgres(pool) => load!(pool),
        }
        .context("load artifact and repository access")
    }

    pub async fn pipeline_artifacts(
        &self,
        repo_id: i64,
        pipeline_id: i64,
    ) -> Result<Option<Vec<ArtifactListItem>>> {
        let pipeline = "SELECT EXISTS (SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
                                      WHERE p.id = $1 AND p.repo_id = $2 AND r.deleted_at = '')";
        let artifacts = "SELECT a.id, a.name, a.size_bytes AS size, a.job_id, a.created_at
                         FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id
                         JOIN repos r ON r.id = p.repo_id
                         WHERE a.pipeline_id = $1 AND p.repo_id = $2 AND r.deleted_at = ''
                         ORDER BY a.name, a.id";
        macro_rules! load {
            ($pool:expr) => {{
                let exists: bool = sqlx::query_scalar(pipeline)
                    .bind(pipeline_id)
                    .bind(repo_id)
                    .fetch_one($pool)
                    .await
                    .context("load repository pipeline")?;
                if !exists {
                    return Ok(None);
                }
                sqlx::query_as(artifacts)
                    .bind(pipeline_id)
                    .bind(repo_id)
                    .fetch_all($pool)
                    .await
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => load!(pool),
            Pool::Postgres(pool) => load!(pool),
        }
        .map(Some)
        .context("list pipeline artifacts")
    }

    pub async fn count_release_asset_download(&self, id: i64) -> Result<()> {
        self.require_write_access()?;
        let sql = "UPDATE release_assets SET download_count = download_count + 1 WHERE id = $1";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query(sql).bind(id).execute(pool).await.map(|_| ()),
            Pool::Postgres(pool) => sqlx::query(sql).bind(id).execute(pool).await.map(|_| ()),
        }
        .context("record release asset download")
    }
}
