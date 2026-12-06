use crate::{
    AccountCredential, Identity, Pool, PullRequestError, ReadableRepository, Store,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::{Stream, StreamExt, pin_mut};
use serde::Serialize;
use sqlx::QueryBuilder;
use std::future::Future;

const FILE_BATCH_ROWS: usize = 64;
const FILE_BATCH_BYTES: usize = 2 * 1024 * 1024;
const CONTRIBUTOR_BATCH_ROWS: usize = 128;

pub struct IndexFile {
    pub path: String,
    pub content: String,
}

pub struct ContributorSnapshot {
    pub email: String,
    pub name: String,
    pub commits: i64,
    pub last_seen: DateTime<Utc>,
}

pub struct RepositoryIndex<'a> {
    pub id: i64,
    pub branch: &'a str,
    pub license_spdx: &'a str,
    pub license_path: &'a str,
    pub contributors: &'a [ContributorSnapshot],
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Contributor {
    email: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<String>,
    commits: i64,
    last_seen: String,
    #[serde(skip)]
    total: i64,
}

#[derive(Default, Serialize, sqlx::FromRow)]
pub struct RepositoryLicense {
    pub spdx: String,
    pub path: String,
}

pub enum RepositoryMetadata<'a> {
    Contributors(&'a [ContributorSnapshot]),
    License(&'a RepositoryLicense),
}

impl Store {
    pub async fn indexed_contributors(
        &self,
        repo: i64,
        actor: i64,
        limit: i64,
    ) -> Result<(i64, Vec<Contributor>)> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
            SELECT c.email, c.name, u.id AS user_id, CAST(u.username AS TEXT) AS login,
                c.commits, c.last_seen, COUNT(*) OVER () AS total
            FROM repo_contributors c JOIN visible_repo r ON r.id = c.repo_id
            LEFT JOIN users u ON u.id = c.user_id AND u.deleted_at = '' AND u.retired_at = ''
            ORDER BY c.commits DESC, c.email LIMIT $3"
        );
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .bind(limit)
                    .fetch_all($pool)
                    .await
            };
        }
        let contributors: Vec<Contributor> = match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("load indexed contributors")?;
        Ok((
            contributors.first().map_or(0, |row| row.total),
            contributors,
        ))
    }

    pub async fn indexed_license(
        &self,
        repo: i64,
        actor: i64,
    ) -> Result<Option<RepositoryLicense>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
            SELECT r.license_spdx AS spdx, r.license_path AS path
            FROM repos r JOIN visible_repo v ON v.id = r.id"
        );
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .fetch_optional($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("load indexed repository license")
    }

    pub async fn replace_repository_metadata(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        metadata: RepositoryMetadata<'_>,
        still_current: impl Future<Output = Result<bool>>,
    ) -> Result<(), PullRequestError> {
        let (mut tx, can_write) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        if !can_write {
            return Err(PullRequestError::Forbidden);
        }
        match metadata {
            RepositoryMetadata::Contributors(contributors) => {
                tx.replace_index_contributors(repo.id, contributors).await?;
            }
            RepositoryMetadata::License(license) => {
                tx.set_index_license(repo.id, &license.spdx, &license.path)
                    .await?;
            }
        }
        if !still_current.await? {
            return Err(PullRequestError::Changed);
        }
        tx.commit().await.context("commit repository metadata")?;
        Ok(())
    }

    /// Keep the previous snapshot readable until the whole replacement commits.
    /// The final ref check prevents publishing a tree which has already moved.
    pub async fn replace_repository_index(
        &self,
        index: RepositoryIndex<'_>,
        files: impl Stream<Item = Result<IndexFile>>,
        still_current: impl Future<Output = Result<bool>>,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = tx.locking_sql(
            "SELECT id FROM repos WHERE id = $1 AND default_branch = $2 AND deleted_at = ''",
            "SELECT id FROM repos WHERE id = $1 AND default_branch = $2 AND deleted_at = '' FOR UPDATE",
        );
        let live: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sql).bind(index.id).bind(index.branch),
            fetch_optional
        )?;
        if live.is_none() {
            return Ok(());
        }
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM file_index WHERE repo_id = $1 AND ref = $2")
                .bind(index.id)
                .bind(index.branch),
            execute
        )
        .context("replace repository search index")?;
        pin_mut!(files);
        let mut batch = Vec::with_capacity(FILE_BATCH_ROWS);
        let mut bytes = 0;
        while let Some(file) = files.next().await {
            let file = file?;
            bytes += file.path.len() + file.content.len();
            batch.push(file);
            if batch.len() == FILE_BATCH_ROWS || bytes >= FILE_BATCH_BYTES {
                tx.insert_index_files(&index, &batch).await?;
                batch.clear();
                bytes = 0;
            }
        }
        if !batch.is_empty() {
            tx.insert_index_files(&index, &batch).await?;
        }
        tx.replace_index_contributors(index.id, index.contributors)
            .await?;
        tx.set_index_license(index.id, index.license_spdx, index.license_path)
            .await?;
        if still_current.await? {
            tx.commit()
                .await
                .context("commit repository index snapshot")?;
        }
        Ok(())
    }
}

impl UploadTransaction {
    async fn replace_index_contributors(
        &mut self,
        id: i64,
        contributors: &[ContributorSnapshot],
    ) -> Result<()> {
        storage_query!(
            self,
            sqlx::query("DELETE FROM repo_contributors WHERE repo_id = $1").bind(id),
            execute
        )?;
        for batch in contributors.chunks(CONTRIBUTOR_BATCH_ROWS) {
            self.insert_index_contributors(id, batch).await?;
        }
        Ok(())
    }

    async fn set_index_license(&mut self, id: i64, spdx: &str, path: &str) -> Result<()> {
        storage_query!(
            self,
            sqlx::query("UPDATE repos SET license_spdx = $1, license_path = $2 WHERE id = $3")
                .bind(spdx)
                .bind(path)
                .bind(id),
            execute
        )?;
        Ok(())
    }

    async fn insert_index_files(
        &mut self,
        index: &RepositoryIndex<'_>,
        files: &[IndexFile],
    ) -> Result<()> {
        macro_rules! insert {
            ($tx:expr) => {{
                let mut query =
                    QueryBuilder::new("INSERT INTO file_index (repo_id, ref, path, content) ");
                query.push_values(files, |mut row, file| {
                    row.push_bind(index.id)
                        .push_bind(index.branch)
                        .push_bind(&file.path)
                        .push_bind(&file.content);
                });
                query.build().execute(&mut **$tx).await.map(|_| ())
            }};
        }
        match self {
            Self::Sqlite(tx) => insert!(tx),
            Self::Postgres(tx) => insert!(tx),
        }
        .context("index repository files")
    }

    async fn insert_index_contributors(
        &mut self,
        id: i64,
        contributors: &[ContributorSnapshot],
    ) -> Result<()> {
        let email = self.locking_sql("staged.email", "CAST(staged.email AS citext)");
        macro_rules! insert {
            ($tx:expr) => {{
                let mut query = QueryBuilder::new("WITH staged(email, name, commits, last_seen) AS (");
                query.push_values(contributors, |mut row, contributor| {
                    row.push_bind(&contributor.email)
                        .push_bind(&contributor.name)
                        .push_bind(contributor.commits)
                        .push_bind(contributor.last_seen.to_rfc3339_opts(SecondsFormat::Secs, true));
                });
                query.push(") INSERT INTO repo_contributors (repo_id, email, name, user_id, commits, last_seen) SELECT ")
                    .push_bind(id)
                    .push(", staged.email, staged.name, users.id, staged.commits, staged.last_seen FROM staged LEFT JOIN users ON users.email = ")
                    .push(email);
                query.build().execute(&mut **$tx).await.map(|_| ())
            }};
        }
        match self {
            Self::Sqlite(tx) => insert!(tx),
            Self::Postgres(tx) => insert!(tx),
        }
        .context("refresh repository contributors")
    }
}
