use anyhow::Context;
use jiff::Timestamp;
use serde::Serialize;

use crate::{
    AccountCredential, CiRequestContext, Identity, PipelineControlError, ReadableRepository,
    Repository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_policy::APPROVAL_SCOPE,
    site_settings::lock_site_admin,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositorySettings {
    id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_id: Option<i64>,
    owner: String,
    name: String,
    description: String,
    is_private: bool,
    is_archived: bool,
    wiki_enabled: bool,
    parent_id: Option<i64>,
    default_branch: String,
    updated_at: String,
    can_admin: bool,
    can_write: bool,
}

pub struct PendingRepositoryDeletion {
    tx: UploadTransaction,
    park_wiki: bool,
}

impl PendingRepositoryDeletion {
    pub(crate) fn new(tx: UploadTransaction, park_wiki: bool) -> Self {
        Self { tx, park_wiki }
    }

    pub fn park_wiki(&self) -> bool {
        self.park_wiki
    }

    pub async fn commit(self) -> anyhow::Result<()> {
        self.tx.commit().await.context("commit repository deletion")
    }
}

impl Store {
    /// None indicates that organization policy governs the current default branch.
    pub async fn update_repository_settings(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        description: &str,
        private: bool,
        default_branch: &str,
        approval_root: Option<i64>,
    ) -> Result<Option<RepositorySettings>, PipelineControlError> {
        let mut tx = self.begin_repository_admin_change(repo, actor).await?;
        let default_branch = if default_branch.is_empty() {
            &repo.default_branch
        } else {
            default_branch
        };
        if default_branch != repo.default_branch {
            let sql = format!(
                "{APPROVAL_SCOPE}
                 SELECT org_id, (SELECT id FROM approval_groups WHERE parent_id IS NULL),
                        EXISTS (SELECT 1 FROM approval_groups g
                                JOIN group_merge_approvals p ON p.org_id = g.id
                                WHERE p.branch = '')
                 FROM target"
            );
            let (org_id, root, governed): (Option<i64>, Option<i64>, bool) = storage_query!(
                &mut tx,
                sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo.id),
                fetch_one
            )?;
            if root != approval_root || (org_id.is_some() && root.is_none()) {
                return Err(PipelineControlError::RepositoryChanged);
            }
            if governed {
                return Ok(None);
            }
        }
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE repos SET description = $2, is_private = $3, default_branch = $4,
                                  updated_at = $5 WHERE id = $1"
            )
            .bind(repo.id)
            .bind(description)
            .bind(i64::from(private))
            .bind(default_branch)
            .bind(now()),
            execute
        )?;
        if private {
            storage_query!(
                &mut tx,
                sqlx::query("UPDATE repository_pages SET public_access = 0 WHERE repo_id = $1 AND public_access <> 0")
                    .bind(repo.id),
                execute
            )?;
        }
        Ok(Some(finish_settings(tx, repo.id).await?))
    }

    pub async fn set_repository_archived(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        archived: bool,
    ) -> Result<RepositorySettings, PipelineControlError> {
        let mut tx = self.begin_repository_admin_change(repo, actor).await?;
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE repos SET is_archived = $2, updated_at = $3 WHERE id = $1")
                .bind(repo.id)
                .bind(i64::from(archived))
                .bind(now()),
            execute
        )?;
        finish_settings(tx, repo.id).await
    }

    pub async fn soft_delete_repository(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
    ) -> Result<(), PipelineControlError> {
        let mut tx = self
            .begin_repository_admin_change(repo, request.actor)
            .await?;
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE repos SET deleted_at = $2 WHERE id = $1")
                .bind(repo.id)
                .bind(now()),
            execute
        )?;
        let slug = format!("{}/{}", repo.namespace, repo.name);
        record_audit(&mut tx, Some(request), "repo.delete.soft", repo.id, &slug).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Keeps the slug reserved until the caller has moved its Git directory aside.
    pub async fn prepare_hard_repository_deletion(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
    ) -> Result<PendingRepositoryDeletion, PipelineControlError> {
        let mut tx = self
            .begin_repository_admin_change(repo, request.actor)
            .await?;
        require_current_site_admin(&mut tx, request.actor).await?;
        prepare_hard_deletion(tx, repo, Some(request)).await
    }

    /// The local operator already has direct write access to the database and Git volume.
    pub async fn prepare_cli_repository_deletion(
        &self,
        repository: &Repository,
    ) -> Result<PendingRepositoryDeletion, PipelineControlError> {
        let (tx, repo) = self.begin_cli_repository_change(repository).await?;
        prepare_hard_deletion(tx, &repo, None).await
    }

    pub(crate) async fn begin_cli_repository_change(
        &self,
        expected: &Repository,
    ) -> Result<(UploadTransaction, ReadableRepository), PipelineControlError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin CLI repository change")?;
        tx.lock_repository_change(expected.id).await?;
        let repo: ReadableRepository = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT r.id, r.org_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
                        r.name, r.description, r.is_private <> 0 AS is_private,
                        r.is_archived <> 0 AS is_archived, r.wiki_enabled <> 0 AS wiki_enabled,
                        r.parent_id, r.default_branch, r.updated_at, FALSE AS can_write
                 FROM repos r JOIN users u ON u.id = r.owner_id
                 LEFT JOIN orgs o ON o.id = r.org_id
                 WHERE r.id = $1 AND r.deleted_at = ''"
            )
            .bind(expected.id),
            fetch_optional
        )?
        .ok_or(PipelineControlError::RepositoryNotFound)?;
        if repo.namespace != expected.namespace || repo.name != expected.name {
            return Err(PipelineControlError::RepositoryChanged);
        }
        Ok((tx, repo))
    }

    /// A commit error may mean the database committed before the connection failed.
    /// Hold the row while restoring files only if the same repository still owns the slug.
    pub async fn recover_failed_repository_deletion(
        &self,
        id: i64,
        namespace: &str,
        name: &str,
        recover: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let lock = tx.locking_sql(
            "SELECT id FROM repos WHERE id = $1",
            "SELECT id FROM repos WHERE id = $1 FOR UPDATE",
        );
        let locked: Option<i64> =
            storage_query!(&mut tx, sqlx::query_scalar(lock).bind(id), fetch_optional)?;
        if locked.is_none() {
            return Ok(false);
        }
        let current: Option<(String, String)> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name
                 FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
                 WHERE r.id = $1"
            )
            .bind(id),
            fetch_optional
        )?;
        if current.is_some_and(|(owner, slug)| owner == namespace && slug == name) {
            recover()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Returns false if the repository is active or has already been purged.
    pub async fn restore_repository_from_trash(
        &self,
        id: i64,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        validate_files: impl FnOnce(&str, &str) -> anyhow::Result<()>,
    ) -> Result<bool, PipelineControlError> {
        let mut tx = self
            .begin_site_write_transaction()
            .await
            .context("begin repository restore")?;
        if lock_site_admin(&mut tx, request.actor.id, credential)
            .await?
            .is_none()
        {
            return Err(PipelineControlError::Forbidden);
        }
        let lookup = tx.locking_sql(
            "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name
             FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
             WHERE r.id = $1 AND r.deleted_at <> ''",
            "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name
             FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
             WHERE r.id = $1 AND r.deleted_at <> '' FOR UPDATE OF r",
        );
        let location: Option<(String, String)> =
            storage_query!(&mut tx, sqlx::query_as(lookup).bind(id), fetch_optional)?;
        let Some((owner, name)) = location else {
            return Ok(false);
        };
        validate_files(&owner, &name).map_err(|_| PipelineControlError::RepositoryChanged)?;
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE repos SET deleted_at = '' WHERE id = $1").bind(id),
            execute
        )?;
        record_audit(&mut tx, Some(request), "trash.restore", id, "").await?;
        tx.commit().await?;
        Ok(true)
    }
}

async fn prepare_hard_deletion(
    mut tx: UploadTransaction,
    repo: &ReadableRepository,
    request: Option<&CiRequestContext<'_>>,
) -> Result<PendingRepositoryDeletion, PipelineControlError> {
    let park_wiki =
        !crate::repository_wiki::wiki_path_claimed_in(&mut tx, &repo.namespace, &repo.name).await?;
    storage_query!(
        &mut tx,
        sqlx::query("DELETE FROM repos WHERE id = $1").bind(repo.id),
        execute
    )?;
    let slug = format!("{}/{}", repo.namespace, repo.name);
    record_audit(&mut tx, request, "repo.delete.hard", repo.id, &slug).await?;
    Ok(PendingRepositoryDeletion::new(tx, park_wiki))
}

async fn require_current_site_admin(
    tx: &mut UploadTransaction,
    actor: &Identity,
) -> Result<(), PipelineControlError> {
    let sql = tx.locking_sql(
        "SELECT CAST(username AS TEXT) FROM users
         WHERE id = $1 AND id > 0 AND is_admin <> 0 AND deleted_at = '' AND retired_at = ''",
        "SELECT CAST(username AS TEXT) FROM users
         WHERE id = $1 AND id > 0 AND is_admin <> 0 AND deleted_at = '' AND retired_at = '' FOR SHARE",
    );
    let username: Option<String> =
        storage_query!(tx, sqlx::query_scalar(sql).bind(actor.id), fetch_optional)?;
    if username.as_deref() != Some(actor.username.as_str()) {
        return Err(PipelineControlError::Forbidden);
    }
    Ok(())
}

async fn finish_settings(
    mut tx: UploadTransaction,
    id: i64,
) -> Result<RepositorySettings, PipelineControlError> {
    let mut settings: RepositorySettings = storage_query!(
        &mut tx,
        sqlx::query_as(
            "SELECT r.id, r.org_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner, r.name,
                    r.description, r.is_private <> 0 AS is_private, r.is_archived <> 0 AS is_archived,
                    r.wiki_enabled <> 0 AS wiki_enabled, r.parent_id, r.default_branch, r.updated_at,
                    TRUE AS can_admin, r.is_archived = 0 AS can_write
             FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
             WHERE r.id = $1"
        )
        .bind(id),
        fetch_one
    )?;
    tx.commit().await?;
    settings.updated_at = settings
        .updated_at
        .parse::<Timestamp>()
        .map(|time| format!("{time:.0}"))
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".into());
    Ok(settings)
}

async fn record_audit(
    tx: &mut UploadTransaction,
    request: Option<&CiRequestContext<'_>>,
    action: &str,
    id: i64,
    name: &str,
) -> anyhow::Result<()> {
    let (actor_id, actor_name, ip, user_agent, detail) =
        request.map_or((None, "", "", "", r#"{"source":"cli"}"#), |request| {
            (
                Some(request.actor.id),
                request.actor.username.as_str(),
                request.ip,
                request.user_agent,
                "",
            )
        });
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events
                (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
             VALUES ($1, $2, $3, $4, 'repo', $5, $6, $7, $8, $9)"
        )
        .bind(now())
        .bind(actor_id)
        .bind(actor_name)
        .bind(action)
        .bind(id)
        .bind(name)
        .bind(ip)
        .bind(user_agent)
        .bind(detail),
        execute
    )
    .context("record repository deletion or restoration audit")
}
