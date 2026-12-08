use crate::{Pool, Store};
use anyhow::{Context, Result};
use std::fmt;

#[derive(Clone, Copy)]
pub enum ObjectCollection {
    Lfs,
    CiArtifacts,
    ReleaseAssets,
}

impl fmt::Display for ObjectCollection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Lfs => "LFS objects",
            Self::CiArtifacts => "CI artifacts",
            Self::ReleaseAssets => "release assets",
        })
    }
}

/// A snapshot of the object identity and metadata used for a conditional cutover.
pub struct StoredObject {
    collection: ObjectCollection,
    owner_id: i64,
    job_id: Option<i64>,
    pub id: i64,
    pub location: String,
    pub size: i64,
    pub sha256: Option<String>,
}

impl StoredObject {
    /// Return the canonical local location and remote key, respectively.
    pub fn keys(&self) -> Option<(String, String)> {
        match self.collection {
            ObjectCollection::Lfs => {
                let key = lfs_object_key(self.owner_id, self.sha256.as_deref()?)?;
                Some((key.clone(), key))
            }
            ObjectCollection::CiArtifacts => {
                ci_artifact_keys(self.owner_id, self.job_id?, &self.location)
            }
            ObjectCollection::ReleaseAssets => release_asset_keys(self.owner_id, &self.location),
        }
    }
}

pub(crate) fn ci_artifact_keys(
    pipeline_id: i64,
    job_id: i64,
    location: &str,
) -> Option<(String, String)> {
    if pipeline_id <= 0 || job_id <= 0 {
        return None;
    }
    let name = object_basename(location)?;
    let local = format!("{pipeline_id}/{job_id}/{name}");
    let remote = format!("artifacts/{local}");
    Some((local, remote))
}

pub(crate) fn release_asset_keys(release_id: i64, location: &str) -> Option<(String, String)> {
    if release_id <= 0 {
        return None;
    }
    let name = object_basename(location)?;
    let local = format!("{release_id}/{name}");
    let remote = format!("release-assets/{local}");
    Some((local, remote))
}

pub fn lfs_object_key(repo_id: i64, oid: &str) -> Option<String> {
    if repo_id <= 0 || oid.len() != 64 || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("lfs/{repo_id}/{}/{oid}", &oid[..2]))
}

fn object_basename(location: &str) -> Option<&str> {
    // Stored locations may contain an absolute path; only the generated
    // filename belongs to the object key, while the owning row supplies directories.
    let name = location.trim_end_matches('/').rsplit('/').next()?;
    if matches!(name, "" | "." | "..") || name.contains(['\\', '\0', '\r', '\n']) {
        return None;
    }
    Some(name)
}

#[derive(sqlx::FromRow)]
struct ObjectRow {
    id: i64,
    owner_id: i64,
    job_id: Option<i64>,
    sha256: Option<String>,
    size: i64,
    location: String,
}

impl Store {
    pub async fn objects_to_migrate(
        &self,
        collection: ObjectCollection,
        after: i64,
    ) -> Result<Vec<StoredObject>> {
        let sql = match collection {
            ObjectCollection::Lfs => {
                "SELECT id, repo_id AS owner_id, CAST(NULL AS BIGINT) AS job_id,
                        oid AS sha256, size, blob_path AS location
                 FROM lfs_objects WHERE id > $1 ORDER BY id LIMIT 100"
            }
            ObjectCollection::CiArtifacts => {
                "SELECT id, pipeline_id AS owner_id, job_id, CAST(NULL AS TEXT) AS sha256,
                        size_bytes AS size, storage_path AS location
                 FROM ci_artifacts WHERE id > $1 ORDER BY id LIMIT 100"
            }
            ObjectCollection::ReleaseAssets => {
                "SELECT id, release_id AS owner_id, CAST(NULL AS BIGINT) AS job_id,
                        CAST(NULL AS TEXT) AS sha256, size_bytes AS size, storage_path AS location
                 FROM release_assets WHERE id > $1 ORDER BY id LIMIT 100"
            }
        };
        let rows: Vec<ObjectRow> = match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).bind(after).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).bind(after).fetch_all(pool).await,
        }
        .with_context(|| format!("load {collection} after record {after}"))?;
        Ok(rows
            .into_iter()
            .map(|row| StoredObject {
                collection,
                owner_id: row.owner_id,
                job_id: row.job_id,
                id: row.id,
                location: row.location,
                size: row.size,
                sha256: row.sha256,
            })
            .collect())
    }

    pub async fn set_migrated_object_location(
        &self,
        object: &StoredObject,
        new_location: &str,
    ) -> Result<bool> {
        self.require_write_access()?;
        let sql = match object.collection {
            ObjectCollection::Lfs => {
                "UPDATE lfs_objects SET blob_path = $1
                 WHERE id = $2 AND blob_path = $3 AND size = $4 AND repo_id = $5 AND oid = $6"
            }
            ObjectCollection::CiArtifacts => {
                "UPDATE ci_artifacts SET storage_path = $1
                 WHERE id = $2 AND storage_path = $3 AND size_bytes = $4
                   AND pipeline_id = $5 AND job_id = $6"
            }
            ObjectCollection::ReleaseAssets => {
                "UPDATE release_assets SET storage_path = $1
                 WHERE id = $2 AND storage_path = $3 AND size_bytes = $4 AND release_id = $5"
            }
        };
        macro_rules! update {
            ($pool:expr) => {{
                let query = sqlx::query(sql)
                    .bind(new_location)
                    .bind(object.id)
                    .bind(&object.location)
                    .bind(object.size)
                    .bind(object.owner_id);
                let query = match object.collection {
                    ObjectCollection::Lfs => query.bind(object.sha256.as_deref()),
                    ObjectCollection::CiArtifacts => query.bind(object.job_id),
                    ObjectCollection::ReleaseAssets => query,
                };
                query
                    .execute($pool)
                    .await
                    .map(|result| result.rows_affected())
            }};
        }
        // The conditional UPDATE commits as one statement in both databases.
        let changed = match &self.pool {
            Pool::Sqlite(pool) => update!(pool),
            Pool::Postgres(pool) => update!(pool),
        }
        .with_context(|| format!("update {} location", object.collection))?;
        Ok(changed == 1)
    }
}
