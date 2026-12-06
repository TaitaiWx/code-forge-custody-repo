use anyhow::Context;
use chrono::{SecondsFormat, Utc};
use serde::Serialize;

use crate::{
    AccountCredential, Identity, LoginContext, PendingRepository, Pool, ReadableRepository,
    RepositoryCreationError, Store,
    lfs_write::{UploadTransaction, storage_query},
    repository_creation::{RepositoryReservation, lock_repository_creator, reserve_repository},
};

#[derive(Debug)]
pub enum RepositoryForkError {
    NotFound,
    Forbidden,
    Changed,
    OwnRepository,
    Create(RepositoryCreationError),
}

impl From<RepositoryCreationError> for RepositoryForkError {
    fn from(error: RepositoryCreationError) -> Self {
        Self::Create(error)
    }
}

impl From<anyhow::Error> for RepositoryForkError {
    fn from(error: anyhow::Error) -> Self {
        Self::Create(error.into())
    }
}

#[derive(sqlx::FromRow)]
struct ForkSource {
    owner_id: i64,
    org_id: Option<i64>,
    namespace: String,
    name: String,
    description: String,
    is_private: bool,
    default_branch: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct ForkSourceOption {
    pub id: i64,
    pub owner: String,
    pub name: String,
    pub is_root: bool,
}

impl Store {
    pub async fn list_fork_sources(
        &self,
        target_id: i64,
        actor_id: i64,
    ) -> anyhow::Result<Vec<ForkSourceOption>> {
        let sql = "WITH lineage AS (
             SELECT COALESCE(r.parent_id, r.id) AS root_id, viewer.id AS viewer_id,
                    viewer.is_admin <> 0 AS site_admin
             FROM repos r JOIN users viewer ON viewer.id = $2 AND viewer.id > 0
             LEFT JOIN org_members m ON (m.org_id, m.user_id) = (r.org_id, viewer.id)
             LEFT JOIN repo_collaborators c ON (c.repo_id, c.user_id) = (r.id, viewer.id)
             WHERE r.id = $1 AND r.deleted_at = '' AND viewer.deleted_at = ''
               AND viewer.retired_at = ''
               AND (r.is_private = 0 OR viewer.is_admin <> 0
                   OR (r.org_id IS NULL AND r.owner_id = viewer.id)
                   OR COALESCE(m.role, '') <> '' OR c.user_id IS NOT NULL)
         )
         SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                r.name, r.id = f.root_id AS is_root
         FROM lineage f JOIN repos r ON r.id = f.root_id OR r.parent_id = f.root_id
         JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
         LEFT JOIN org_members m ON (m.org_id, m.user_id) = (r.org_id, f.viewer_id)
         LEFT JOIN repo_collaborators c ON (c.repo_id, c.user_id) = (r.id, f.viewer_id)
         WHERE r.deleted_at = '' AND (r.is_private = 0 OR f.site_admin
             OR (r.org_id IS NULL AND r.owner_id = f.viewer_id)
             OR (r.id = f.root_id AND (COALESCE(m.role, '') <> '' OR c.user_id IS NOT NULL))
             OR (r.id <> f.root_id AND (m.role IN ('owner', 'admin', 'member')
                                      OR c.perm IN ('admin', 'write'))))
         ORDER BY is_root DESC, r.updated_at DESC, r.id";
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_as(sql)
                    .bind(target_id)
                    .bind(actor_id)
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("list visible fork sources")
    }

    /// Revalidate the actor, source and its read grant after staging the clone.
    pub async fn begin_repository_fork(
        &self,
        source: &ReadableRepository,
        actor_id: i64,
        credentials: AccountCredential<'_>,
        name: &str,
        request: LoginContext<'_>,
        durable_id: bool,
    ) -> Result<PendingRepository, RepositoryForkError> {
        let reserved_id = self.reserve_repository_id(durable_id).await?;
        let mut tx = self
            .begin_repository_transaction(durable_id)
            .await
            .context("begin fork")?;
        let current = lock_source(&mut tx, source.id)
            .await?
            .ok_or(RepositoryForkError::NotFound)?;
        let (actor, _) = lock_repository_creator(&mut tx, actor_id, credentials).await?;
        if current.namespace != source.namespace
            || current.name != source.name
            || current.default_branch != source.default_branch
        {
            return Err(RepositoryForkError::Changed);
        }
        if current.org_id.is_none() && current.owner_id == actor.id {
            return Err(RepositoryForkError::OwnRepository);
        }
        if current.is_private
            && !actor.is_admin
            && !lock_private_grant(&mut tx, source.id, &current, &actor).await?
        {
            return Err(RepositoryForkError::Forbidden);
        }

        let at = Utc::now();
        let repo = reserve_repository(
            &mut tx,
            actor.id,
            RepositoryReservation {
                org_id: None,
                namespace: actor.username.clone(),
                name,
                description: &current.description,
                private: current.is_private || source.is_private,
                default_branch: &current.default_branch,
                parent_id: Some(source.id),
            },
            at,
            reserved_id,
        )
        .await?;
        record_fork(
            &mut tx,
            &repo,
            &current,
            &actor,
            request,
            &at.to_rfc3339_opts(SecondsFormat::Nanos, true),
        )
        .await?;
        Ok(PendingRepository::new(tx, repo))
    }
}

async fn lock_source(tx: &mut UploadTransaction, id: i64) -> anyhow::Result<Option<ForkSource>> {
    let lock = tx.locking_sql("", " FOR SHARE OF r");
    let sql = format!(
        "SELECT r.owner_id, r.org_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
                r.name, r.description, r.is_private <> 0 AS is_private, r.default_branch
         FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
         WHERE r.id = $1 AND r.deleted_at = ''{lock}"
    );
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_optional
    )
    .context("lock fork source")
}

async fn lock_private_grant(
    tx: &mut UploadTransaction,
    source_id: i64,
    source: &ForkSource,
    actor: &Identity,
) -> anyhow::Result<bool> {
    if let Some(org_id) = source.org_id {
        let sql = tx.locking_sql(
            "SELECT user_id FROM org_members WHERE org_id = $1 AND user_id = $2 AND role <> ''",
            "SELECT user_id FROM org_members WHERE org_id = $1 AND user_id = $2 AND role <> '' FOR SHARE",
        );
        let member: Option<i64> = storage_query!(
            &mut *tx,
            sqlx::query_scalar(sql).bind(org_id).bind(actor.id),
            fetch_optional
        )
        .context("lock fork organization membership")?;
        if member.is_some() {
            return Ok(true);
        }
    }
    let sql = tx.locking_sql(
        "SELECT user_id FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2",
        "SELECT user_id FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2 FOR SHARE",
    );
    let collaborator: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sql).bind(source_id).bind(actor.id),
        fetch_optional
    )
    .context("lock fork collaborator grant")?;
    Ok(collaborator.is_some())
}

async fn record_fork(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    source: &ForkSource,
    actor: &Identity,
    request: LoginContext<'_>,
    timestamp: &str,
) -> anyhow::Result<()> {
    let slug = format!("{}/{}", repo.namespace, repo.name);
    let detail =
        serde_json::json!({ "parent": { "owner": source.namespace, "name": source.name } })
            .to_string();
    storage_query!(
        &mut *tx,
        sqlx::query(
            "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
             VALUES ($1, $2, 'repo.forked', $3, $4)"
        )
        .bind(repo.id)
        .bind(actor.id)
        .bind(&detail)
        .bind(timestamp),
        execute
    )
    .context("record repository fork activity")?;
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id,
                                       target_name, ip, user_agent, detail)
             VALUES ($1, $2, $3, 'repo.fork', 'repo', $4, $5, $6, $7, $8)"
        )
        .bind(timestamp)
        .bind(actor.id)
        .bind(&actor.username)
        .bind(repo.id)
        .bind(slug)
        .bind(request.ip)
        .bind(request.user_agent)
        .bind(detail),
        execute
    )
    .context("record repository fork audit")
}
