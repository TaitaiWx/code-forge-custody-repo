use std::collections::HashMap;

use anyhow::{Context, Result};

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, ReadableRepository, ReleaseAsset,
    Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_tag_write::check_tag_write_access,
};

const SELECT_RELEASE: &str = "SELECT r.id, r.tag, r.name, r.body, (r.is_draft <> 0) AS is_draft,
                                    (r.is_prerelease <> 0) AS is_prerelease,
                                    COALESCE(r.github_author, CAST(u.username AS TEXT)) AS author, r.created_at, r.updated_at
                             FROM releases r JOIN users u ON u.id = r.author_id";

#[derive(sqlx::FromRow)]
pub struct Release {
    pub id: i64,
    pub tag: String,
    pub name: String,
    pub body: String,
    pub is_draft: bool,
    pub is_prerelease: bool,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
}

pub struct ReleaseNotes<'a> {
    pub name: &'a str,
    pub body: &'a str,
    pub is_draft: bool,
    pub is_prerelease: bool,
}

#[derive(Debug)]
pub enum ReleaseMutationError {
    Repository(PipelineControlError),
    CredentialChanged,
    AdminOnly,
    NotFound,
    TagRequired,
    TagExists,
    ReleaseChanged,
}

impl From<PipelineControlError> for ReleaseMutationError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for ReleaseMutationError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}

impl From<sqlx::Error> for ReleaseMutationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Repository(error.into())
    }
}

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

pub(crate) use for_pool;
impl Store {
    pub async fn list_releases(&self, repository_id: i64) -> Result<Vec<Release>> {
        let sql = format!(
            "{SELECT_RELEASE} WHERE r.repo_id = $1 ORDER BY rtrim(r.created_at, 'Z') DESC, r.id DESC"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repository_id)
            .fetch_all(pool)
            .await)
        .context("list repository releases")
    }

    pub async fn release_by_tag(&self, repository_id: i64, tag: &str) -> Result<Option<Release>> {
        let sql = format!("{SELECT_RELEASE} WHERE r.repo_id = $1 AND r.tag = $2");
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repository_id)
            .bind(tag)
            .fetch_optional(pool)
            .await)
        .context("load repository release")
    }

    pub async fn repository_release_assets(
        &self,
        repository_id: i64,
    ) -> Result<HashMap<i64, Vec<ReleaseAsset>>> {
        #[derive(sqlx::FromRow)]
        struct AssetRow {
            release_id: i64,
            #[sqlx(flatten)]
            asset: ReleaseAsset,
        }

        let sql = "SELECT a.release_id, a.id, a.name, a.size_bytes AS size, a.content_type,
                          a.download_count, a.created_at
                   FROM release_assets a JOIN releases r ON r.id = a.release_id
                   WHERE r.repo_id = $1 ORDER BY a.release_id, a.name, a.id";
        let rows: Vec<AssetRow> = for_pool!(self, |pool| sqlx::query_as(sql)
            .bind(repository_id)
            .fetch_all(pool)
            .await)
        .context("list assets for repository releases")?;
        let mut releases: HashMap<i64, Vec<ReleaseAsset>> = HashMap::new();
        for row in rows {
            releases.entry(row.release_id).or_default().push(row.asset);
        }
        Ok(releases)
    }

    pub async fn publish_builds(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        tag: &str,
        notes: ReleaseNotes<'_>,
        builds: &[crate::VerifiedBuild],
    ) -> Result<Release, ReleaseMutationError> {
        let tx = self
            .begin_release_write(repository, actor, credential, tag, false)
            .await?;
        self.insert_release(tx, repository.id, actor.id, tag, notes, builds)
            .await
    }

    pub async fn publish_tag(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        request: &crate::ReleaseRequest,
        notes: ReleaseNotes<'_>,
        builds: &[crate::VerifiedBuild],
    ) -> Result<Release, ReleaseMutationError> {
        let (mut tx, admin) = self.begin_pipeline_control(repository, actor).await?;
        check_tag_write_access(&mut tx, repository.id, &request.tag, admin).await?;
        let pending: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM release_requests WHERE repo_id=$1 AND tag=$2
                AND commit_sha=$3 AND actor_id=$4 AND expires>$6
                AND EXISTS(SELECT 1 FROM release_rules WHERE repo_id=$1 AND names=$5)
                RETURNING repo_id"
            )
            .bind(repository.id)
            .bind(&request.tag)
            .bind(&request.commit_sha)
            .bind(actor.id)
            .bind(&request.names)
            .bind(jiff::Timestamp::now().as_second()),
            fetch_optional
        )?;
        if pending.is_none()
            || builds.is_empty()
            || !request
                .names
                .split(',')
                .eq(builds.iter().map(|b| b.artifact.name.as_str()))
            || !builds.iter().all(|b| {
                b.artifact.commit_sha == request.commit_sha
                    && matches!(b.artifact.git_ref.as_str(), "main" | "refs/heads/main")
            })
        {
            return Err(ReleaseMutationError::NotFound);
        }
        self.insert_release(tx, repository.id, actor.id, &request.tag, notes, builds)
            .await
    }

    async fn insert_release(
        &self,
        mut tx: UploadTransaction,
        repository_id: i64,
        actor_id: i64,
        tag: &str,
        notes: ReleaseNotes<'_>,
        builds: &[crate::VerifiedBuild],
    ) -> Result<Release, ReleaseMutationError> {
        if tag.is_empty() {
            return Err(ReleaseMutationError::TagRequired);
        }
        let name = if notes.name.is_empty() {
            tag
        } else {
            notes.name
        };
        let at = now();
        let release_id: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO releases (repo_id, tag, name, body, is_draft, is_prerelease,
                                       author_id, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
                 ON CONFLICT (repo_id, tag) DO NOTHING RETURNING id"
            )
            .bind(repository_id)
            .bind(tag)
            .bind(name)
            .bind(notes.body)
            .bind(i64::from(notes.is_draft))
            .bind(i64::from(notes.is_prerelease))
            .bind(actor_id)
            .bind(&at),
            fetch_optional
        )
        .context("create repository release")?;
        let release_id = release_id.ok_or(ReleaseMutationError::TagExists)?;
        attach_builds(&mut tx, repository_id, release_id, builds).await?;
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM release_requests WHERE repo_id=$1 AND tag=$2")
                .bind(repository_id)
                .bind(tag),
            execute
        )?;
        let payload = serde_json::json!({"tag": tag}).to_string();
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
                 VALUES ($1, $2, 'release.created', $3, $4)"
            )
            .bind(repository_id)
            .bind(actor_id)
            .bind(payload)
            .bind(at),
            execute
        )
        .context("record release creation activity")?;
        let release = load_release_in(&mut tx, release_id).await?;
        tx.commit().await.context("commit release creation")?;
        Ok(release)
    }

    pub async fn update_release(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        release: &Release,
        notes: ReleaseNotes<'_>,
        builds: &[crate::VerifiedBuild],
    ) -> Result<Release, ReleaseMutationError> {
        let mut tx = self
            .begin_release_write(repository, actor, credential, &release.tag, false)
            .await?;
        let changed: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE releases SET name = $1, body = $2, is_draft = $3,
                                     is_prerelease = $4, updated_at = $5
                 WHERE id = $6 AND repo_id = $7 AND updated_at=$8 RETURNING id"
            )
            .bind(notes.name)
            .bind(notes.body)
            .bind(i64::from(notes.is_draft))
            .bind(i64::from(notes.is_prerelease))
            .bind(now())
            .bind(release.id)
            .bind(repository.id)
            .bind(&release.updated_at),
            fetch_optional
        )
        .context("update repository release")?;
        let changed = changed.ok_or(ReleaseMutationError::ReleaseChanged)?;
        attach_builds(&mut tx, repository.id, changed, builds).await?;
        let release = load_release_in(&mut tx, changed).await?;
        tx.commit().await.context("commit release update")?;
        Ok(release)
    }

    pub async fn delete_release(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        release: &Release,
    ) -> Result<(), ReleaseMutationError> {
        let mut tx = self
            .begin_release_write(repository, actor, credential, &release.tag, true)
            .await?;
        // Cascading asset deletes enqueue their stored payloads through the
        // database trigger and remove their bytes from live quota accounting.
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar("DELETE FROM releases WHERE id = $1 AND repo_id = $2 RETURNING id")
                .bind(release.id)
                .bind(repository.id),
            fetch_optional
        )
        .context("delete repository release")?;
        if deleted.is_none() {
            return Err(ReleaseMutationError::NotFound);
        }
        tx.commit().await.context("commit release deletion")?;
        Ok(())
    }

    pub async fn authorize_release_write(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        tag: &str,
    ) -> Result<(), ReleaseMutationError> {
        self.begin_release_write(repository, actor, credential, tag, false)
            .await?
            .commit()
            .await
            .context("finish checking release write access")?;
        Ok(())
    }

    pub(crate) async fn begin_release_write(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        tag: &str,
        admin_only: bool,
    ) -> Result<UploadTransaction, ReleaseMutationError> {
        // Release metadata and uploads have historically honored repository
        // roles even when Git pushes are disabled by the archive setting.
        let result = self
            .begin_repository_change(repository, actor, true, false)
            .await;
        let (mut tx, can_admin) = match result {
            Err(PipelineControlError::Forbidden) if admin_only => {
                return Err(ReleaseMutationError::AdminOnly);
            }
            result => result?,
        };
        if admin_only && !can_admin {
            return Err(ReleaseMutationError::AdminOnly);
        }
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(ReleaseMutationError::CredentialChanged);
        }
        check_tag_write_access(&mut tx, repository.id, tag, can_admin).await?;
        Ok(tx)
    }
}

async fn attach_builds(
    tx: &mut UploadTransaction,
    repo: i64,
    release: i64,
    builds: &[crate::VerifiedBuild],
) -> Result<(), ReleaseMutationError> {
    let Some(first) = builds.first() else {
        return Ok(());
    };
    for build in builds {
        build.lock(tx, repo, &first.artifact.commit_sha).await?;
        storage_query!(
            &mut *tx,
            sqlx::query(
                "INSERT INTO release_artifacts(release_id,artifact_id,signature_id)
                VALUES($1,$2,$3) ON CONFLICT(release_id,artifact_id) DO NOTHING"
            )
            .bind(release)
            .bind(build.artifact.id)
            .bind(build.signature),
            execute
        )?;
    }
    Ok(())
}

async fn load_release_in(tx: &mut UploadTransaction, id: i64) -> Result<Release> {
    let sql = format!("{SELECT_RELEASE} WHERE r.id = $1");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_one
    )
    .context("load saved release fields")
}
