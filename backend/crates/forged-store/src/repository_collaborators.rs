use anyhow::Context;
use chrono::DateTime;
use serde::Serialize;

use crate::{
    Identity, PipelineControlError, Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct RepositoryCollaborator {
    pub user_id: i64,
    pub username: String,
    pub perm: String,
}

#[derive(Debug)]
pub enum CollaboratorChangeError {
    Repository(PipelineControlError),
    UserNotFound,
    OwnerImplicit,
    InvalidPermission,
    CollaboratorNotFound,
}

impl From<PipelineControlError> for CollaboratorChangeError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<sqlx::Error> for CollaboratorChangeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Repository(error.into())
    }
}

const ACTIVE_VIEWER: &str = "JOIN users viewer ON viewer.id = $1 AND viewer.id > 0
    AND viewer.deleted_at = '' AND viewer.retired_at = ''";

const REPOSITORY_VISIBLE: &str = "(viewer.is_admin <> 0 OR r.is_private = 0
    OR (r.org_id IS NULL AND r.owner_id = viewer.id)
    OR EXISTS (
        SELECT 1 FROM repo_collaborators viewer_collaborator
        WHERE viewer_collaborator.repo_id = r.id AND viewer_collaborator.user_id = viewer.id
    )
    OR EXISTS (
        SELECT 1 FROM org_members membership
        WHERE membership.org_id = r.org_id AND membership.user_id = viewer.id
    ))";

macro_rules! fetch_all {
    ($store:expr, $query:expr) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).fetch_all(pool).await,
            Pool::Postgres(pool) => ($query).fetch_all(pool).await,
        }
    };
}

impl Store {
    pub async fn visible_repositories(
        &self,
        viewer_id: i64,
    ) -> anyhow::Result<Vec<ReadableRepository>> {
        let sql = format!(
            "SELECT r.id, CAST(COALESCE(o.name, repo_owner.username) AS TEXT) AS namespace,
                    r.name, r.description, r.is_private <> 0 AS is_private,
                    r.is_archived <> 0 AS is_archived, r.wiki_enabled <> 0 AS wiki_enabled,
                    r.parent_id, r.default_branch, r.updated_at, FALSE AS can_write
             FROM repos r
             JOIN users repo_owner ON repo_owner.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id
             {ACTIVE_VIEWER}
             WHERE r.deleted_at = '' AND {REPOSITORY_VISIBLE}
             ORDER BY r.updated_at DESC"
        );
        let mut repositories: Vec<ReadableRepository> = fetch_all!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(viewer_id)
        )
        .context("list visible repositories")?;
        for repository in &mut repositories {
            repository.updated_at = DateTime::parse_from_rfc3339(&repository.updated_at)
                .map(|timestamp| timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned());
        }
        Ok(repositories)
    }

    pub async fn repository_collaborators(
        &self,
        repository: &ReadableRepository,
        viewer_id: i64,
    ) -> anyhow::Result<Vec<RepositoryCollaborator>> {
        let sql = format!(
            "SELECT c.user_id, CAST(u.username AS TEXT) AS username, c.perm
             FROM repos r
             JOIN users repo_owner ON repo_owner.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id
             {ACTIVE_VIEWER}
             JOIN repo_collaborators c ON c.repo_id = r.id
             JOIN users u ON u.id = c.user_id
             WHERE r.id = $2 AND r.deleted_at = ''
                 AND CAST(COALESCE(o.name, repo_owner.username) AS TEXT) = $3 AND r.name = $4
                 AND {REPOSITORY_VISIBLE}
             ORDER BY u.username"
        );
        fetch_all!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(viewer_id)
                .bind(repository.id)
                .bind(&repository.namespace)
                .bind(&repository.name)
        )
        .context("list repository collaborators")
    }

    pub async fn set_repository_collaborator(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        username: &str,
        perm: Option<&str>,
    ) -> Result<RepositoryCollaborator, CollaboratorChangeError> {
        let mut tx = self
            .begin_repository_admin_change(repository, actor)
            .await?;
        let username_parameter = match &tx {
            UploadTransaction::Sqlite(_) => "$1",
            UploadTransaction::Postgres(_) => "CAST($1 AS citext)",
        };
        let sql = format!(
            "SELECT u.id, CAST(u.username AS TEXT), (r.org_id IS NULL AND r.owner_id = u.id)
             FROM users u JOIN repos r ON r.id = $2
             WHERE u.username = {username_parameter} AND u.id > 0
                 AND u.deleted_at = '' AND u.retired_at = ''"
        );
        let (user_id, username, owner_implicit): (i64, String, bool) = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(username)
                .bind(repository.id),
            fetch_optional
        )?
        .ok_or(CollaboratorChangeError::UserNotFound)?;
        if owner_implicit {
            return Err(CollaboratorChangeError::OwnerImplicit);
        }
        let perm = perm
            .filter(|perm| matches!(*perm, "read" | "write" | "admin"))
            .ok_or(CollaboratorChangeError::InvalidPermission)?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO repo_collaborators (repo_id, user_id, perm, created_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (repo_id, user_id) DO UPDATE SET perm = excluded.perm"
            )
            .bind(repository.id)
            .bind(user_id)
            .bind(perm)
            .bind(now()),
            execute
        )?;
        tx.commit().await?;
        Ok(RepositoryCollaborator {
            user_id,
            username,
            perm: perm.to_owned(),
        })
    }

    pub async fn remove_repository_collaborator(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        user_id: i64,
    ) -> Result<(), CollaboratorChangeError> {
        let mut tx = self
            .begin_repository_admin_change(repository, actor)
            .await?;
        let removed: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2
                 RETURNING user_id"
            )
            .bind(repository.id)
            .bind(user_id),
            fetch_optional
        )?;
        if removed.is_none() {
            return Err(CollaboratorChangeError::CollaboratorNotFound);
        }
        tx.commit().await?;
        Ok(())
    }
}
