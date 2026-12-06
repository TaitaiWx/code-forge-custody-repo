use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::{
    AccountCredential, CiRequestContext, Identity, PipelineControlError, Pool, ReadableRepository,
    Store,
    account_credentials::{lock_account_credential, read_account_credential},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::{optional_seconds, seconds},
    repository_protections::audit_repository_change,
};

pub struct NewRepositoryWebhook<'a> {
    pub url: &'a str,
    pub secret: &'a str,
    pub events: &'a str,
    pub transformer: &'a str,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryWebhook {
    id: i64,
    url: String,
    events: String,
    active: bool,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    last_status: i64,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_seconds"
    )]
    last_at: Option<String>,
    transformer: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryWebhookDelivery {
    id: i64,
    event: String,
    status: String,
    attempts: i64,
    attempt_max: i64,
    last_status: i64,
    last_error: String,
    #[serde(serialize_with = "seconds")]
    next_run_at: String,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_seconds"
    )]
    finished_at: Option<String>,
}

#[derive(Debug)]
pub enum WebhookManagementError {
    Repository(PipelineControlError),
    Unauthorized,
    NotFound,
}

impl From<PipelineControlError> for WebhookManagementError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for WebhookManagementError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}

impl Store {
    pub async fn repository_webhooks(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<Vec<RepositoryWebhook>, WebhookManagementError> {
        let mut tx = self
            .begin_webhook_read(repo, actor, credential, true)
            .await?;
        let hooks = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT id, url, events, active <> 0 AS active, created_at, last_status, last_at,
                        COALESCE(NULLIF(transformer, ''), 'raw') AS transformer
                 FROM webhooks WHERE repo_id = $1 ORDER BY id"
            )
            .bind(repo.id),
            fetch_all
        )
        .context("list repository webhooks")?;
        tx.commit().await.context("commit webhook read")?;
        Ok(hooks)
    }

    pub async fn repository_webhook_deliveries(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        hook_id: i64,
        limit: i64,
    ) -> Result<Vec<RepositoryWebhookDelivery>, WebhookManagementError> {
        let limit = if (1..=100).contains(&limit) {
            limit
        } else {
            30
        };
        let mut tx = self
            .begin_webhook_read(repo, actor, credential, false)
            .await?;
        let deliveries = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT d.id, d.event, d.status, d.attempts, d.attempt_max, d.last_status,
                        d.last_error, d.next_run_at, d.created_at, d.finished_at
                 FROM webhook_deliveries d JOIN webhooks h ON h.id = d.webhook_id AND h.repo_id = d.repo_id
                 WHERE d.repo_id = $1 AND d.webhook_id = $2
                 ORDER BY d.created_at DESC, d.id DESC LIMIT $3"
            )
            .bind(repo.id)
            .bind(hook_id)
            .bind(limit),
            fetch_all
        )
        .context("list repository webhook deliveries")?;
        tx.commit().await.context("commit webhook delivery read")?;
        Ok(deliveries)
    }

    pub async fn create_repository_webhook(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        new: NewRepositoryWebhook<'_>,
    ) -> Result<i64, WebhookManagementError> {
        let mut tx = self
            .begin_webhook_change(repo, request.actor, credential)
            .await?;
        let events = if new.events.is_empty() {
            "push,pr,issue,pipeline"
        } else {
            new.events
        };
        let transformer = if new.transformer.is_empty() {
            "raw"
        } else {
            new.transformer
        };
        let id: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO webhooks (repo_id, url, secret, events, active, created_at, transformer)
                 VALUES ($1, $2, $3, $4, 1, $5, $6) RETURNING id"
            )
            .bind(repo.id)
            .bind(new.url)
            .bind(new.secret)
            .bind(events)
            .bind(now())
            .bind(transformer),
            fetch_one
        )
        .context("create repository webhook")?;
        // Chat webhook destinations may put a credential in the URL path.
        audit_repository_change(
            &mut tx,
            repo,
            request,
            "webhook.create",
            json!({"id": id, "events": events, "transformer": transformer}),
        )
        .await?;
        tx.commit()
            .await
            .context("commit repository webhook creation")?;
        Ok(id)
    }

    pub async fn delete_repository_webhook(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<(), WebhookManagementError> {
        let mut tx = self
            .begin_webhook_change(repo, request.actor, credential)
            .await?;
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar("DELETE FROM webhooks WHERE repo_id = $1 AND id = $2 RETURNING id")
                .bind(repo.id)
                .bind(id),
            fetch_optional
        )
        .context("delete repository webhook")?;
        deleted.ok_or(WebhookManagementError::NotFound)?;
        audit_repository_change(&mut tx, repo, request, "webhook.delete", json!({"id": id}))
            .await?;
        tx.commit()
            .await
            .context("commit repository webhook deletion")?;
        Ok(())
    }

    async fn begin_webhook_change(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, WebhookManagementError> {
        let mut tx = self.begin_repository_admin_change(repo, actor).await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(WebhookManagementError::Unauthorized);
        }
        Ok(tx)
    }

    async fn begin_webhook_read(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        admin_only: bool,
    ) -> Result<UploadTransaction, WebhookManagementError> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin().await.context("begin webhook read")?)
            }
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await
                    .context("begin webhook read")?,
            ),
        };
        let scope: Option<(String, String, bool, bool)> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT CAST(COALESCE(o.name, repo_owner.username) AS TEXT), r.name,
                        (viewer.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = viewer.id)
                         OR COALESCE(m.role IN ('owner', 'admin'), FALSE)) AS can_admin,
                        (COALESCE(m.role = 'member', FALSE) OR
                         COALESCE(c.perm IN ('write', 'admin'), FALSE)) AS other_writer
                 FROM repos r JOIN users repo_owner ON repo_owner.id = r.owner_id
                 LEFT JOIN orgs o ON o.id = r.org_id
                 JOIN users viewer ON viewer.id = $2 AND viewer.deleted_at = '' AND viewer.retired_at = ''
                    AND viewer.id > 0 AND CAST(viewer.username AS TEXT) = $3
                 LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = viewer.id
                 LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = viewer.id
                 WHERE r.id = $1 AND r.deleted_at = ''"
            )
            .bind(repo.id)
            .bind(actor.id)
            .bind(&actor.username),
            fetch_optional
        )
        .context("check repository access for webhooks")?;
        let (namespace, name, admin, other_writer) =
            scope.ok_or(PipelineControlError::RepositoryNotFound)?;
        if namespace != repo.namespace || name != repo.name {
            return Err(PipelineControlError::RepositoryChanged.into());
        }
        if !(admin || (!admin_only && other_writer)) {
            return Err(PipelineControlError::Forbidden.into());
        }
        if !read_account_credential(&mut tx, actor.id, credential).await? {
            return Err(WebhookManagementError::Unauthorized);
        }
        Ok(tx)
    }
}
