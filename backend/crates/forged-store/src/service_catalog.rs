use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::{
    AccountCredential, BranchWriteError, BranchWritePolicy, CiRequestContext, Identity,
    PipelineControlError, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    lfs_write::{UploadTransaction, storage_query},
    pipeline_read::VISIBLE_REPOSITORY,
    repository_branch_write::{verify_branch_target, verify_branch_write_kind},
    repository_protections::audit_repository_event,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct CatalogDeployment {
    environment: String,
    commit_sha: String,
    state: String,
    #[sqlx(flatten)]
    #[serde(skip_serializing_if = "CatalogDeploymentObservation::is_unobserved")]
    observation: CatalogDeploymentObservation,
}

#[derive(Serialize, sqlx::FromRow)]
struct CatalogDeploymentObservation {
    #[serde(skip_serializing_if = "String::is_empty")]
    sync_request: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    requested_at: String,
    observed_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    sync_status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    health_status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    observed_revision: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    operation_phase: String,
}

impl CatalogDeploymentObservation {
    fn is_unobserved(&self) -> bool {
        self.observed_at.is_empty()
    }
}

pub struct CatalogBootstrapReservation(UploadTransaction);

impl CatalogBootstrapReservation {
    pub async fn finish(
        mut self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        revision: &str,
    ) -> Result<()> {
        audit_repository_event(
            &mut self.0,
            repo.id,
            &repo.name,
            request,
            "catalog.bootstrap",
            &json!({"revision": revision}).to_string(),
        )
        .await?;
        self.0
            .commit()
            .await
            .context("finish catalog template audit")
    }
}

macro_rules! catalog_query {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

impl Store {
    pub async fn service_catalog_repositories(
        &self,
        actor_id: i64,
        namespace: &str,
        after_id: i64,
        limit: i64,
    ) -> Result<Vec<ReadableRepository>> {
        let namespace_arg = match &self.pool {
            Pool::Sqlite(_) => "$2",
            Pool::Postgres(_) => "CAST($2 AS citext)",
        };
        let sql = format!(
            "SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
                r.name, r.description, r.is_private <> 0 AS is_private,
                r.is_archived <> 0 AS is_archived, r.wiki_enabled <> 0 AS wiki_enabled,
                r.parent_id, r.default_branch, r.updated_at, FALSE AS can_write
             FROM service_catalog_repositories catalog
             JOIN repos r ON r.id = catalog.repo_id
             JOIN users u ON u.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id
             JOIN users actor ON actor.id = $1 AND actor.id > 0
                 AND actor.deleted_at = '' AND actor.retired_at = ''
             WHERE catalog.repo_id > $3 AND r.deleted_at = ''
                AND ({namespace_arg} = '' OR COALESCE(o.name, u.username) = {namespace_arg})
                AND (r.is_private = 0 OR actor.is_admin <> 0
                    OR (r.org_id IS NULL AND r.owner_id = actor.id)
                    OR EXISTS (SELECT 1 FROM org_members m
                        WHERE m.org_id = r.org_id AND m.user_id = actor.id AND m.role <> '')
                    OR EXISTS (SELECT 1 FROM repo_collaborators c
                        WHERE c.repo_id = r.id AND c.user_id = actor.id))
             ORDER BY catalog.repo_id LIMIT $4"
        );
        let mut repos: Vec<ReadableRepository> = catalog_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(actor_id)
                .bind(namespace)
                .bind(after_id)
                .bind(limit),
            fetch_all
        )
        .context("list visible service catalog repositories")?;
        repos
            .iter_mut()
            .for_each(ReadableRepository::normalize_updated_at);
        Ok(repos)
    }

    pub async fn service_catalog_registered(&self, repo_id: i64, actor_id: i64) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM service_catalog_repositories
             WHERE repo_id IN ({VISIBLE_REPOSITORY}))"
        );
        catalog_query!(
            self,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id),
            fetch_one
        )
        .context("look up service catalog registration")
    }

    pub async fn service_catalog_deployment(
        &self,
        repo_id: i64,
        actor_id: i64,
    ) -> Result<Option<CatalogDeployment>> {
        let sql = format!(
            "SELECT d.environment_name AS environment, d.commit_sha, d.state,
                COALESCE(observation.sync_state, '') AS sync_request,
                COALESCE(observation.requested_at, '') AS requested_at,
                COALESCE(observation.observed_at, '') AS observed_at,
                COALESCE(observation.sync_status, '') AS sync_status,
                COALESCE(observation.health_status, '') AS health_status,
                COALESCE(observation.revision, '') AS observed_revision,
                COALESCE(observation.operation_phase, '') AS operation_phase
             FROM deployments d
             LEFT JOIN deployment_deliveries observation ON observation.deployment_id = d.id
                AND d.argo_application <> ''
             WHERE d.repo_id IN ({VISIBLE_REPOSITORY}) ORDER BY d.id DESC LIMIT 1"
        );
        catalog_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id),
            fetch_optional
        )
        .context("look up latest service catalog deployment")
    }

    pub async fn set_service_catalog_registration(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        revision: Option<&str>,
    ) -> Result<(), BranchWriteError> {
        let mut tx = self
            .begin_repository_admin_change(repo, request.actor)
            .await?;
        require_catalog_credential(&mut tx, request.actor, credential).await?;
        let (statement, action, detail) = if let Some(revision) = revision {
            (
                "INSERT INTO service_catalog_repositories (repo_id) VALUES ($1)
                 ON CONFLICT (repo_id) DO NOTHING",
                "catalog.register",
                json!({"revision": revision}).to_string(),
            )
        } else {
            (
                "DELETE FROM service_catalog_repositories WHERE repo_id = $1",
                "catalog.unregister",
                String::new(),
            )
        };
        storage_query!(&mut tx, sqlx::query(statement).bind(repo.id), execute)
            .context("update service catalog registration")?;
        audit_repository_event(&mut tx, repo.id, &repo.name, request, action, &detail).await?;
        tx.commit()
            .await
            .context("commit service catalog registration")?;
        Ok(())
    }

    pub async fn preflight_catalog_bootstrap(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        advertised_default: bool,
        approval_root: Option<i64>,
    ) -> Result<(), BranchWriteError> {
        let mut tx = self.begin_catalog_bootstrap(repo, actor).await?;
        verify_branch_target(
            &mut tx,
            repo.id,
            &repo.default_branch,
            advertised_default,
            approval_root,
            true,
        )
        .await?;
        tx.commit()
            .await
            .context("finish catalog branch creation check")?;
        Ok(())
    }

    pub async fn reserve_catalog_bootstrap(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        policy: BranchWritePolicy<'_>,
    ) -> Result<CatalogBootstrapReservation, BranchWriteError> {
        if policy.branch != repo.default_branch {
            return Err(BranchWriteError::PolicyChanged);
        }
        let mut tx = self.begin_catalog_bootstrap(repo, actor).await?;
        require_catalog_credential(&mut tx, actor, credential).await?;
        verify_branch_write_kind(&mut tx, repo.id, &policy, true).await?;
        Ok(CatalogBootstrapReservation(tx))
    }

    async fn begin_catalog_bootstrap(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
    ) -> Result<UploadTransaction, BranchWriteError> {
        let (tx, can_admin) = self.begin_reviewable_repository_change(repo, actor).await?;
        if !can_admin {
            return Err(PipelineControlError::Forbidden.into());
        }
        Ok(tx)
    }
}

async fn require_catalog_credential(
    tx: &mut UploadTransaction,
    actor: &Identity,
    credential: AccountCredential<'_>,
) -> Result<(), BranchWriteError> {
    if !lock_account_credential(tx, actor.id, credential).await? {
        return Err(BranchWriteError::CredentialChanged);
    }
    Ok(())
}
