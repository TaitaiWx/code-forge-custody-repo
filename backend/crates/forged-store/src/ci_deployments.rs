use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};
use serde_json::json;

use crate::{
    Identity, PipelineControlError, Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pipeline_read::VISIBLE_REPOSITORY,
    push_policy::{branch_pattern_matches, valid_branch_pattern},
    runner_lease::DISPATCHABLE_RUNNER_PIPELINE,
    webhooks::enqueue_webhooks_in_transaction,
};

const ENVIRONMENT_COLUMNS: &str = "id, repo_id, name, url, description,
    (require_approval <> 0) AS require_approval, branch_pattern, created_at, updated_at";
const DEPLOYMENT_COLUMNS: &str =
    "id, repo_id, environment_id, environment_name, commit_sha, branch,
    state, pipeline_id, triggered_by, triggered_by_name, approved_by, approved_by_name,
    log_url, description, gitops_revision, created_at, updated_at, finished_at";

#[derive(Serialize, sqlx::FromRow)]
pub struct CiEnvironment {
    pub id: i64,
    repo_id: i64,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    pub require_approval: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch_pattern: String,
    #[serde(serialize_with = "timestamp")]
    created_at: String,
    #[serde(serialize_with = "timestamp")]
    updated_at: String,
}

impl CiEnvironment {
    pub fn valid_branch_pattern(pattern: &str) -> bool {
        valid_branch_pattern(pattern)
    }

    pub fn allows_branch(&self, reference: &str) -> bool {
        environment_allows_branch(&self.branch_pattern, reference)
    }
}

pub(crate) fn environment_allows_branch(pattern: &str, reference: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
    !(branch.is_empty() || branch == reference && reference.starts_with("refs/"))
        && branch_pattern_matches(pattern, branch)
}

#[derive(Serialize)]
pub struct CiEnvironmentRow {
    pub environment: CiEnvironment,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<CiDeployment>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct CiDeployment {
    pub id: i64,
    repo_id: i64,
    environment_id: i64,
    environment_name: String,
    commit_sha: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    branch: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pipeline_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    triggered_by: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    triggered_by_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_by: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    approved_by_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    log_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    gitops_revision: String,
    #[serde(serialize_with = "timestamp")]
    created_at: String,
    #[serde(serialize_with = "timestamp")]
    updated_at: String,
    #[serde(serialize_with = "timestamp")]
    finished_at: String,
}

pub struct CiEnvironmentConfig<'a> {
    pub name: &'a str,
    pub url: &'a str,
    pub description: &'a str,
    pub require_approval: bool,
    pub branch_pattern: &'a str,
}

pub struct NewCiDeployment<'a> {
    pub environment: &'a CiEnvironment,
    pub reference: &'a str,
    pub commit_sha: &'a str,
    pub description: &'a str,
    pub log_url: &'a str,
}

pub struct CiRequestContext<'a> {
    pub actor: &'a Identity,
    pub ip: &'a str,
    pub user_agent: &'a str,
}

fn timestamp<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let normalized = DateTime::parse_from_rfc3339(value).map(|time| {
        let raw = time
            .with_timezone(&Utc)
            .format("%Y-%m-%dT%H:%M:%S%.9f")
            .to_string();
        format!("{}Z", raw.trim_end_matches('0').trim_end_matches('.'))
    });
    serializer.serialize_str(normalized.as_deref().unwrap_or("0001-01-01T00:00:00Z"))
}

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

async fn record_audit(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    request: &CiRequestContext<'_>,
    action: &str,
    detail: serde_json::Value,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events
                (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
             VALUES ($1, $2, $3, $4, 'repo', $5, $6, $7, $8, $9)",
        )
        .bind(now())
        .bind(request.actor.id)
        .bind(&request.actor.username)
        .bind(action)
        .bind(repo.id)
        .bind(format!("{}/{}", repo.namespace, repo.name))
        .bind(request.ip)
        .bind(request.user_agent)
        .bind(detail.to_string()),
        execute
    )
    .context("record CI deployment audit")?;
    Ok(())
}

impl Store {
    pub async fn ci_environment(&self, repo_id: i64, name: &str) -> Result<Option<CiEnvironment>> {
        let sql = format!(
            "SELECT {ENVIRONMENT_COLUMNS} FROM environments WHERE repo_id = $1 AND name = $2"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(name)
            .fetch_optional(pool)
            .await)
        .context("load CI environment")
    }

    pub async fn ci_environments(
        &self,
        repo_id: i64,
        actor_id: i64,
    ) -> Result<Vec<CiEnvironmentRow>> {
        let sql = format!(
            "SELECT {ENVIRONMENT_COLUMNS} FROM environments
             WHERE repo_id IN ({VISIBLE_REPOSITORY}) ORDER BY name"
        );
        let environments: Vec<CiEnvironment> =
            for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id)
                .fetch_all(pool)
                .await)
            .context("list CI environments")?;

        let sql = format!(
            "SELECT {DEPLOYMENT_COLUMNS} FROM deployments WHERE id IN (
                SELECT MAX(id) FROM deployments WHERE repo_id IN ({VISIBLE_REPOSITORY})
                GROUP BY environment_id)"
        );
        let latest: Vec<CiDeployment> =
            for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id)
                .fetch_all(pool)
                .await)
            .context("load latest deployment per environment")?;
        let mut latest: HashMap<_, _> = latest
            .into_iter()
            .map(|deployment| (deployment.environment_id, deployment))
            .collect();
        Ok(environments
            .into_iter()
            .map(|environment| CiEnvironmentRow {
                latest: latest.remove(&environment.id),
                environment,
            })
            .collect())
    }

    pub async fn upsert_ci_environment(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        config: &CiEnvironmentConfig<'_>,
    ) -> Result<CiEnvironment, PipelineControlError> {
        if !valid_branch_pattern(config.branch_pattern) {
            return Err(anyhow!("invalid environment branch pattern").into());
        }
        let mut tx = self.begin_deployment_change(repo, request, true).await?;
        let sql = format!(
            "INSERT INTO environments
                (repo_id, name, url, description, require_approval, branch_pattern, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
             ON CONFLICT(repo_id, name) DO UPDATE SET url = excluded.url,
                 description = excluded.description, require_approval = excluded.require_approval,
                 branch_pattern = excluded.branch_pattern, updated_at = excluded.updated_at
             RETURNING {ENVIRONMENT_COLUMNS}"
        );
        let environment = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(config.name)
                .bind(config.url)
                .bind(config.description)
                .bind(i64::from(config.require_approval))
                .bind(config.branch_pattern)
                .bind(now()),
            fetch_one
        )
        .context("upsert CI environment")?;
        record_audit(
            &mut tx,
            repo,
            request,
            "environment.upsert",
            json!({"env": config.name, "require_approval": config.require_approval}),
        )
        .await?;
        tx.commit().await?;
        Ok(environment)
    }

    pub async fn delete_ci_environment(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        name: &str,
    ) -> Result<bool, PipelineControlError> {
        let mut tx = self.begin_deployment_change(repo, request, true).await?;
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM environments WHERE repo_id = $1 AND name = $2 RETURNING id"
            )
            .bind(repo.id)
            .bind(name),
            fetch_optional
        )
        .context("delete CI environment")?;
        if deleted.is_some() {
            record_audit(
                &mut tx,
                repo,
                request,
                "environment.delete",
                json!({"env": name}),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(deleted.is_some())
    }

    pub async fn create_ci_deployment(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        deployment: &NewCiDeployment<'_>,
    ) -> Result<Option<CiDeployment>, PipelineControlError> {
        let environment = deployment.environment;
        if !environment.allows_branch(deployment.reference) {
            return Err(PipelineControlError::Forbidden);
        }
        let branch = deployment
            .reference
            .strip_prefix("refs/heads/")
            .unwrap_or(deployment.reference);
        // The caller verified the selected branch against this environment
        // snapshot. The INSERT also reads the current approval requirement.
        let mut tx = self.begin_deployment_change(repo, request, false).await?;
        let lock = tx.locking_sql("", " FOR SHARE");
        let sql = format!(
            "INSERT INTO deployments
                 (repo_id, environment_id, environment_name, commit_sha, branch, state,
                  triggered_by, triggered_by_name, log_url, description, created_at, updated_at)
             SELECT repo_id, id, name, $1, $2,
                 CASE WHEN require_approval <> 0 THEN 'pending' ELSE 'in_progress' END,
                 $3, $4, $5, $6, $7, $7
             FROM environments WHERE repo_id = $8 AND id = $9 AND branch_pattern = $10
             {lock} RETURNING {DEPLOYMENT_COLUMNS}"
        );
        let deployment: Option<CiDeployment> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(deployment.commit_sha)
                .bind(branch)
                .bind(request.actor.id)
                .bind(&request.actor.username)
                .bind(deployment.log_url)
                .bind(deployment.description)
                .bind(now())
                .bind(repo.id)
                .bind(environment.id)
                .bind(&environment.branch_pattern),
            fetch_optional
        )
        .context("create CI deployment")?;
        if let Some(created) = &deployment {
            record_audit(
                &mut tx,
                repo,
                request,
                "deployment.create",
                json!({"env": environment.name, "sha": created.commit_sha,
                       "gitops_revision": created.gitops_revision, "state": created.state}),
            )
            .await?;
            queue_deployment_event(&mut tx, repo, "deployment.created", created).await?;
        }
        tx.commit().await?;
        Ok(deployment)
    }

    pub async fn ci_deployment_exists(&self, repo_id: i64, deployment_id: i64) -> Result<bool> {
        for_pool!(self, |pool| sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM deployments WHERE repo_id = $1 AND id = $2)"
        )
        .bind(repo_id)
        .bind(deployment_id)
        .fetch_one(pool)
        .await)
        .context("look up CI deployment")
    }

    pub async fn ci_deployments(
        &self,
        repo_id: i64,
        actor_id: i64,
        environment: &str,
        limit: i64,
    ) -> Result<Vec<CiDeployment>> {
        let limit = if (1..=200).contains(&limit) {
            limit
        } else {
            50
        };
        let sql = format!(
            "SELECT {DEPLOYMENT_COLUMNS} FROM deployments
             WHERE repo_id IN ({VISIBLE_REPOSITORY}) AND ($3 = '' OR environment_name = $3)
             ORDER BY id DESC LIMIT $4"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id)
            .bind(environment)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("list CI deployments")
    }

    pub async fn report_ci_deployment(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        id: i64,
        state: &str,
        log_url: &str,
    ) -> Result<Option<CiDeployment>, PipelineControlError> {
        if !matches!(state, "in_progress" | "success" | "failed") {
            return Err(anyhow!("invalid executor state").into());
        }
        let sql = format!(
            "UPDATE deployments SET state = $1, log_url = COALESCE(NULLIF($2, ''), log_url),
                 updated_at = $3, finished_at = COALESCE(NULLIF(finished_at, ''), $4)
             WHERE repo_id = $5 AND id = $6 AND (state = 'in_progress' OR state = $1)
             RETURNING {DEPLOYMENT_COLUMNS}"
        );
        let at = now();
        let finished = if state == "in_progress" { "" } else { &at };
        let mut tx = self.begin_deployment_change(repo, request, false).await?;
        let deployment: Option<CiDeployment> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(state)
                .bind(log_url)
                .bind(&at)
                .bind(finished)
                .bind(repo.id)
                .bind(id),
            fetch_optional
        )
        .context("report CI deployment state")?;
        if let Some(updated) = &deployment {
            record_audit(
                &mut tx,
                repo,
                request,
                "deployment.update",
                json!({"id": id, "state": state}),
            )
            .await?;
            if state != "in_progress" && updated.finished_at == at {
                crate::notifications::Event::Deployment
                    .notify(&mut tx, id, 0, &at)
                    .await?;
            }
            queue_deployment_event(&mut tx, repo, &format!("deployment.{state}"), updated).await?;
        }
        tx.commit().await?;
        Ok(deployment)
    }

    pub async fn resolve_ci_deployment_approval(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        id: i64,
        approve: bool,
    ) -> Result<Option<CiDeployment>, PipelineControlError> {
        let sql = format!(
            "UPDATE deployments SET state = $1, approved_by = $2, approved_by_name = $3,
                 updated_at = $4, finished_at = $5
             WHERE repo_id = $6 AND id = $7 AND state = 'pending'
             RETURNING {DEPLOYMENT_COLUMNS}"
        );
        let wake = format!(
            "UPDATE pipelines AS p SET dispatch_ready = 1
             WHERE p.id = $1 AND p.repo_id = $2 AND {DISPATCHABLE_RUNNER_PIPELINE}"
        );
        let at = now();
        let (state, action, finished) = if approve {
            ("in_progress", "deployment.approve", "")
        } else {
            ("rejected", "deployment.reject", at.as_str())
        };
        let mut tx = self.begin_deployment_change(repo, request, true).await?;
        let deployment: Option<CiDeployment> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(state)
                .bind(request.actor.id)
                .bind(&request.actor.username)
                .bind(&at)
                .bind(finished)
                .bind(repo.id)
                .bind(id),
            fetch_optional
        )
        .context("resolve CI deployment approval")?;
        if let Some(resolved) = &deployment {
            // Preserve lock ordering with runner finalization: finalization
            // writes in_progress rows, while this transition only owns pending rows.
            if let Some(pipeline_id) = resolved.pipeline_id {
                storage_query!(
                    &mut tx,
                    sqlx::query(sqlx::AssertSqlSafe(wake))
                        .bind(pipeline_id)
                        .bind(repo.id),
                    execute
                )
                .context("wake pipeline after deployment approval")?;
            }
            record_audit(
                &mut tx,
                repo,
                request,
                action,
                json!({"id": id, "gitops_revision": resolved.gitops_revision}),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(deployment)
    }

    async fn begin_deployment_change(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        admin: bool,
    ) -> Result<UploadTransaction, PipelineControlError> {
        let (tx, can_admin) = self.begin_pipeline_control(repo, request.actor).await?;
        if admin && !can_admin {
            return Err(PipelineControlError::Forbidden);
        }
        Ok(tx)
    }
}

async fn queue_deployment_event(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    event: &str,
    deployment: &CiDeployment,
) -> Result<()> {
    let payload = json!({
        "deployment": deployment,
        "repo": {"name": repo.name, "owner": repo.namespace},
    });
    enqueue_webhooks_in_transaction(tx, repo.id, event, &payload).await
}
