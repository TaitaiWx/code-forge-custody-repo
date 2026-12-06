use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use super::{
    PackageVersion, PendingRegistryFile, Pool, RegistryPublishCredential, RegistryPublishError,
    RegistryTarget, VERSION_FIELDS,
};
use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
};

pub struct NpmPackageState {
    pub versions: Vec<PackageVersion>,
    pub tags: BTreeMap<String, String>,
    pub revision: String,
}

pub struct NpmRelease<'a> {
    pub version: &'a str,
    pub digest: &'a str,
    pub size: i64,
    pub metadata: &'a str,
}

pub enum NpmRevisionChange<'a> {
    RemoveAll,
    Retain {
        versions: &'a BTreeSet<String>,
        tags: &'a BTreeMap<String, String>,
    },
    AcknowledgeTarball(&'a str),
}

impl Store {
    pub async fn npm_package_state(&self, id: i64) -> Result<NpmPackageState> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let has_tags = storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM schema_version WHERE version = 68)"
            ),
            fetch_one
        )
        .context("check npm metadata schema")?;
        let state = npm_state(&mut tx, id, has_tags).await?;
        tx.commit().await.context("finish npm metadata read")?;
        Ok(state)
    }

    pub async fn prepare_npm_release(
        &self,
        target: RegistryTarget<'_>,
        releases: &[NpmRelease<'_>],
        description: &str,
        tags: &BTreeMap<String, String>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<PendingRegistryFile, RegistryPublishError> {
        let mut publication = self
            .open_registry_publication(&target, actor, credential)
            .await?;
        let mut existing = npm_state(&mut publication.tx, publication.id, true).await?;
        for release in releases {
            publication
                .record_blob(release.digest, release.size, "application/octet-stream")
                .await?;
            publication
                .record_version(
                    release.version,
                    release.digest,
                    release.size,
                    release.metadata,
                    actor,
                    true,
                )
                .await?;
        }
        existing.tags.extend(tags.clone());
        let available: BTreeSet<_> = existing
            .versions
            .iter()
            .map(|version| version.version.as_str())
            .chain(releases.iter().map(|release| release.version))
            .collect();
        check_tags(&existing.tags, |version| available.contains(version))?;
        replace_tags(&mut publication.tx, publication.id, &existing.tags).await?;
        if !description.is_empty() {
            storage_query!(
                &mut publication.tx,
                sqlx::query("UPDATE packages SET description = $2 WHERE id = $1")
                    .bind(publication.id)
                    .bind(description),
                execute
            )
            .context("save npm package description")?;
        }
        publication.prepare_commit().await
    }

    pub async fn change_npm_revision(
        &self,
        target: RegistryTarget<'_>,
        expected_package: i64,
        revision: &str,
        change: NpmRevisionChange<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<(), RegistryPublishError> {
        let mut publication = self
            .open_registry_metadata(&target, actor, credential)
            .await?;
        if publication.id != expected_package {
            return Err(RegistryPublishError::Conflict);
        }
        let state = npm_state(&mut publication.tx, publication.id, true).await?;
        if state.revision != revision {
            return Err(RegistryPublishError::Conflict);
        }
        match change {
            NpmRevisionChange::AcknowledgeTarball(version) => {
                if state.versions.iter().any(|entry| entry.version == version) {
                    return Err(RegistryPublishError::Conflict);
                }
                // The binary remains subject to the shared reference-aware collector.
                return Ok(());
            }
            NpmRevisionChange::RemoveAll => {
                storage_query!(
                    &mut publication.tx,
                    sqlx::query("DELETE FROM package_versions WHERE package_id = $1")
                        .bind(publication.id),
                    execute
                )
                .context("withdraw all npm versions")?;
            }
            NpmRevisionChange::Retain { versions, tags } => {
                let existing: BTreeSet<&str> = state
                    .versions
                    .iter()
                    .map(|version| version.version.as_str())
                    .collect();
                if versions
                    .iter()
                    .any(|version| !existing.contains(version.as_str()))
                {
                    return Err(RegistryPublishError::Invalid);
                }
                check_tags(tags, |version| versions.contains(version))?;
                for version in state
                    .versions
                    .iter()
                    .filter(|version| !versions.contains(&version.version))
                {
                    storage_query!(
                        &mut publication.tx,
                        sqlx::query(
                            "DELETE FROM package_versions WHERE package_id = $1 AND id = $2"
                        )
                        .bind(publication.id)
                        .bind(version.id),
                        execute
                    )
                    .context("withdraw one npm version")?;
                }
                replace_tags(&mut publication.tx, publication.id, tags).await?;
            }
        }
        publication.prepare_commit().await?.commit().await?;
        Ok(())
    }
}

async fn npm_state(tx: &mut UploadTransaction, id: i64, has_tags: bool) -> Result<NpmPackageState> {
    let sql = format!(
        "SELECT {VERSION_FIELDS} FROM package_versions WHERE package_id = $1
        ORDER BY rtrim(uploaded_at, 'Z') DESC, id DESC"
    );
    let versions: Vec<PackageVersion> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_all
    )
    .context("load npm package versions")?;
    let rows: Vec<(String, String)> = if has_tags {
        storage_query!(
            tx,
            sqlx::query_as("SELECT tag, version FROM npm_dist_tags WHERE package_id = $1").bind(id),
            fetch_all
        )
        .context("load npm distribution tags")?
    } else {
        Vec::new()
    };
    let mut tags: BTreeMap<_, _> = rows.into_iter().collect();
    if tags.is_empty()
        && let Some(latest) = versions.first()
    {
        tags.insert("latest".to_owned(), latest.version.clone());
    }
    let revision = revision(id, &versions, &tags);
    Ok(NpmPackageState {
        versions,
        tags,
        revision,
    })
}

fn revision(id: i64, versions: &[PackageVersion], tags: &BTreeMap<String, String>) -> String {
    let mut hash = Sha256::new();
    hash.update(id.to_le_bytes());
    hash.update((versions.len() as u64).to_le_bytes());
    for version in versions {
        hash.update(version.id.to_le_bytes());
        for value in [&version.version, &version.digest, &version.uploaded_at] {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value);
        }
    }
    for (tag, version) in tags {
        for value in [tag, version] {
            hash.update((value.len() as u64).to_le_bytes());
            hash.update(value);
        }
    }
    format!("1-{}", hex::encode(hash.finalize()))
}

fn check_tags(
    tags: &BTreeMap<String, String>,
    available: impl Fn(&str) -> bool,
) -> Result<(), RegistryPublishError> {
    if tags
        .iter()
        .all(|(tag, version)| !tag.is_empty() && available(version))
    {
        return Ok(());
    }
    Err(RegistryPublishError::Invalid)
}

async fn replace_tags(
    tx: &mut UploadTransaction,
    id: i64,
    tags: &BTreeMap<String, String>,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query("DELETE FROM npm_dist_tags WHERE package_id = $1").bind(id),
        execute
    )
    .context("replace npm distribution tags")?;
    for (tag, version) in tags {
        storage_query!(
            tx,
            sqlx::query("INSERT INTO npm_dist_tags (package_id, tag, version) VALUES ($1, $2, $3)")
                .bind(id)
                .bind(tag)
                .bind(version),
            execute
        )
        .context("save npm distribution tag")?;
    }
    Ok(())
}
