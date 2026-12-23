use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use jiff::Timestamp;
use serde::{Serialize, Serializer};
use serde_json::json;

use crate::{
    Identity, PipelineControlError, Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pipeline_read::VISIBLE_REPOSITORY,
    push_ci::{PendingPushJob, QueuePipeline, ensure_dispatch_workspace, queue_pipeline},
    push_policy::{branch_pattern_matches, valid_branch_pattern},
    repository_tag_write::check_tag_write_access,
    runner_lease::DISPATCHABLE_RUNNER_PIPELINE,
    webhooks::enqueue_webhooks_in_transaction,
};

const ENVIRONMENT_COLUMNS: &str = "id, repo_id, name, url, description,
    (require_approval <> 0) AS require_approval, branch_pattern, created_at, updated_at";
const DEPLOYMENT_COLUMNS: &str =
    "id, repo_id, environment_id, environment_name, commit_sha, branch, artifact_id, signature_id, artifact_sha256, rollback_of,
    state, pipeline_id, triggered_by, triggered_by_name, approved_by, approved_by_name,
    log_url, description, gitops_revision, created_at, updated_at, finished_at";

const REDEPLOY_JOB: &str = "(SELECT j.name FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
    WHERE deployments.state = 'success' AND p.id = deployments.pipeline_id
      AND p.repo_id = deployments.repo_id AND p.commit_sha = deployments.commit_sha
      AND p.status = 'success' AND p.trigger IN ('push', 'manual', 'schedule', 'redeploy')
      AND p.workflow_sha = '' AND j.runner_deployment_id = deployments.id
      AND j.status = 'success' AND j.needs = '' AND j.matrix_key = ''
      AND NOT EXISTS (SELECT 1 FROM jobs sibling WHERE sibling.pipeline_id = p.id
          AND sibling.runner_deployment_id = deployments.id AND sibling.id <> j.id)) AS redeploy_job";

pub(crate) const ACTIVE_DEPLOYMENT: &str = "SELECT EXISTS(
    SELECT 1 FROM deployments WHERE environment_id = $1 AND id <> $3 AND state IN ('pending', 'in_progress')
      AND (pipeline_id IS NULL OR (pipeline_id <> $2 AND EXISTS (
          SELECT 1 FROM pipelines p WHERE p.id = deployments.pipeline_id
            AND p.status IN ('pending', 'running', 'awaiting_approval')))))";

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
    #[serde(skip_serializing_if = "Option::is_none")]
    artifact_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    artifact_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rollback_of: Option<i64>,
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
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    redeploy_job: Option<String>,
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
    pub build: Option<&'a crate::VerifiedBuild>,
    pub rollback_of: Option<i64>,
    pub expected_latest: Option<i64>,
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
    let normalized = value.parse::<Timestamp>().map(|time| {
        let raw = time.strftime("%Y-%m-%dT%H:%M:%S%.9f").to_string();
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

pub(crate) const FAIL_ACTIVE_DEPLOYMENTS: &str =
    "UPDATE deployments SET state = 'failed', updated_at = $2, finished_at = $2
     WHERE pipeline_id = $1 AND state IN ('pending', 'in_progress')";

pub(crate) async fn fail_active_deployments(
    tx: &mut UploadTransaction,
    pipeline_id: i64,
    at: &str,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(FAIL_ACTIVE_DEPLOYMENTS)
            .bind(pipeline_id)
            .bind(at),
        execute
    )?;
    Ok(())
}

async fn lock_environment(
    tx: &mut UploadTransaction,
    repo_id: i64,
    name: &str,
) -> Result<Option<CiEnvironment>> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE");
    let sql = format!(
        "SELECT {ENVIRONMENT_COLUMNS} FROM environments WHERE repo_id = $1 AND name = $2{lock}"
    );
    Ok(storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(name),
        fetch_optional
    )?)
}

async fn require_idle(
    tx: &mut UploadTransaction,
    environment_id: i64,
    except_id: i64,
) -> Result<(), PipelineControlError> {
    let busy: bool = storage_query!(
        tx,
        sqlx::query_scalar(ACTIVE_DEPLOYMENT)
            .bind(environment_id)
            .bind(0_i64)
            .bind(except_id),
        fetch_one
    )?;
    if busy {
        return Err(PipelineControlError::EnvironmentBusy);
    }
    Ok(())
}

async fn insert_deployment(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    request: &CiRequestContext<'_>,
    deployment: &NewCiDeployment<'_>,
    pipeline_id: Option<i64>,
) -> Result<CiDeployment> {
    let environment = deployment.environment;
    let branch = deployment
        .reference
        .strip_prefix("refs/heads/")
        .unwrap_or(deployment.reference);
    let state = if environment.require_approval {
        "pending"
    } else {
        "in_progress"
    };
    let sql = format!(
        "INSERT INTO deployments
            (repo_id, environment_id, environment_name, commit_sha, branch, state, pipeline_id,
             triggered_by, triggered_by_name, log_url, description, created_at, updated_at,artifact_id,signature_id,artifact_sha256,rollback_of)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12,$13,$14,$15,$16) RETURNING {DEPLOYMENT_COLUMNS}"
    );
    let created: CiDeployment = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo.id)
            .bind(environment.id)
            .bind(&environment.name)
            .bind(deployment.commit_sha)
            .bind(branch)
            .bind(state)
            .bind(pipeline_id)
            .bind(request.actor.id)
            .bind(&request.actor.username)
            .bind(deployment.log_url)
            .bind(deployment.description)
            .bind(now())
            .bind(deployment.build.map(|b| b.artifact.id))
            .bind(deployment.build.map(|b| b.signature))
            .bind(deployment.build.map(|b| b.artifact.sha256.as_str()))
            .bind(deployment.rollback_of),
        fetch_one
    )
    .context("create CI deployment")?;
    queue_deployment_event(tx, repo, "deployment.created", &created).await?;
    Ok(created)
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
        let Some(environment) = lock_environment(&mut tx, repo.id, name).await? else {
            return Ok(false);
        };
        require_idle(&mut tx, environment.id, 0).await?;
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
        let mut tx = self
            .begin_deployment_change(repo, request, deployment.build.is_some())
            .await?;
        let Some(current) = lock_environment(&mut tx, repo.id, &environment.name)
            .await?
            .filter(|env| {
                env.id == environment.id && env.branch_pattern == environment.branch_pattern
            })
        else {
            return Ok(None);
        };
        require_idle(&mut tx, current.id, 0).await?;
        if let Some(build) = deployment.build {
            build.lock(&mut tx, repo.id, deployment.commit_sha).await?;
            if build.artifact.git_ref != deployment.reference {
                return Err(PipelineControlError::Forbidden);
            }
            let latest: Option<i64> = storage_query!(
                &mut tx,
                sqlx::query_scalar(
                    "SELECT MAX(id) FROM deployments WHERE repo_id=$1 AND environment_id=$2"
                )
                .bind(repo.id)
                .bind(current.id),
                fetch_one
            )?;
            if deployment.expected_latest != Some(latest.unwrap_or(0)) {
                return Err(PipelineControlError::DeploymentChanged);
            }
            if let Some(source) = deployment.rollback_of {
                let exists: bool = storage_query!(
                    &mut tx,
                    sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM deployments
                         WHERE id=$1 AND repo_id=$2 AND environment_id=$3 AND artifact_id=$4
                         AND state='success' AND artifact_sha256=$5 AND signature_id=$6)"
                    )
                    .bind(source)
                    .bind(repo.id)
                    .bind(current.id)
                    .bind(build.artifact.id)
                    .bind(&build.artifact.sha256)
                    .bind(build.signature),
                    fetch_one
                )?;
                if !exists || source >= latest.unwrap_or(0) {
                    return Err(PipelineControlError::DeploymentChanged);
                }
            }
        } else if deployment.rollback_of.is_some() {
            return Err(PipelineControlError::Forbidden);
        }
        let created = insert_deployment(
            &mut tx,
            repo,
            request,
            &NewCiDeployment {
                environment: &current,
                ..*deployment
            },
            None,
        )
        .await?;
        record_audit(
            &mut tx,
            repo,
            request,
            "deployment.create",
            json!({"env": current.name, "sha": created.commit_sha,
                   "artifact_id":created.artifact_id,"rollback_of":created.rollback_of,"gitops_revision": created.gitops_revision, "state": created.state}),
        )
        .await?;
        tx.commit().await?;
        Ok(Some(created))
    }

    pub async fn redeploy_ci_deployment(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        id: i64,
        expected_latest_id: i64,
        expected_latest_state: &str,
    ) -> Result<(i64, i64), PipelineControlError> {
        let mut tx = self.begin_deployment_change(repo, request, true).await?;
        let sql = format!(
            "SELECT {DEPLOYMENT_COLUMNS}, {REDEPLOY_JOB} FROM deployments WHERE repo_id = $1 AND id = $2"
        );
        let source: CiDeployment = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(id),
            fetch_optional
        )?
        .ok_or(PipelineControlError::DeploymentChanged)?;
        let Some(job_name) = source.redeploy_job else {
            return Err(PipelineControlError::RedeployUnsupported);
        };
        let environment = lock_environment(&mut tx, repo.id, &source.environment_name)
            .await?
            .filter(|env| env.id == source.environment_id)
            .ok_or(PipelineControlError::DeploymentChanged)?;
        let key = format!(
            "redeploy:{}:{id}:{expected_latest_id}:{expected_latest_state}",
            repo.id
        );
        let latest: (i64, String, String, Option<i64>, Option<String>) = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT d.id, d.state, d.commit_sha, d.pipeline_id, p.push_event_key
                 FROM deployments d LEFT JOIN pipelines p ON p.id = d.pipeline_id
                 WHERE d.environment_id = $1 AND d.repo_id = $2 ORDER BY d.id DESC LIMIT 1"
            )
            .bind(environment.id)
            .bind(repo.id),
            fetch_one
        )?;
        if let (Some(pipeline_id), Some(saved)) = (latest.3, latest.4)
            && saved == key
        {
            return Ok((pipeline_id, latest.0));
        }
        if latest.0 != expected_latest_id
            || latest.1 != expected_latest_state
            || id >= latest.0
            || (latest.1 == "success" && latest.2.eq_ignore_ascii_case(&source.commit_sha))
        {
            return Err(PipelineControlError::DeploymentChanged);
        }
        require_idle(&mut tx, environment.id, 0).await?;
        #[derive(sqlx::FromRow)]
        struct SourceJob {
            workflow: String,
            reference: String,
            #[sqlx(flatten)]
            job: PendingPushJob,
        }
        let original: SourceJob = storage_query!(
            &mut tx, sqlx::query_as(
                "SELECT p.workflow, p.ref AS reference, j.name, j.image, j.needs, j.matrix_key, j.labels, j.runner_service_level
                 FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                 WHERE p.id = $1 AND j.runner_deployment_id = $2 AND j.name = $3"
            ).bind(source.pipeline_id).bind(id).bind(&job_name), fetch_one
        )?;
        if !environment.allows_branch(&original.reference)
            || !environment.allows_branch(&source.branch)
        {
            return Err(PipelineControlError::Forbidden);
        }
        if let Some(tag) = original.reference.strip_prefix("refs/tags/") {
            check_tag_write_access(&mut tx, repo.id, tag, true).await?;
        }
        ensure_dispatch_workspace(&mut tx, repo.id).await?;
        let pipeline_id = queue_pipeline(
            &mut tx,
            QueuePipeline {
                repo_id: repo.id,
                commit: &source.commit_sha,
                reference: &original.reference,
                path: &original.workflow,
                trigger: "redeploy",
                timestamp: &now(),
                event_key: Some(&key),
                workflow_sha: "",
            },
            &[original.job],
        )
        .await?
        .ok_or(PipelineControlError::DeploymentChanged)?;
        let created = insert_deployment(
            &mut tx,
            repo,
            request,
            &NewCiDeployment {
                environment: &environment,
                build: None,
                rollback_of: None,
                expected_latest: None,
                reference: &original.reference,
                commit_sha: &source.commit_sha,
                description: &format!("Redeploy #{id} · {job_name}"),
                log_url: "",
            },
            Some(pipeline_id),
        )
        .await?;
        record_audit(
            &mut tx, repo, request, "deployment.redeploy",
            json!({"id": created.id, "source": id, "previous": expected_latest_id, "env": environment.name,
                   "sha": source.commit_sha, "job": job_name, "pipeline_id": pipeline_id, "state": created.state}),
        ).await?;
        tx.commit().await?;
        self.runner_dispatch.notify_one();
        Ok((pipeline_id, created.id))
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
        before: i64,
        limit: i64,
    ) -> Result<Vec<CiDeployment>> {
        let limit = if (1..=200).contains(&limit) {
            limit
        } else {
            50
        };
        let sql = format!(
            "SELECT {DEPLOYMENT_COLUMNS}, {REDEPLOY_JOB} FROM deployments
             WHERE repo_id IN ({VISIBLE_REPOSITORY}) AND ($3 = '' OR environment_name = $3)
             AND id < $4 ORDER BY id DESC LIMIT $5"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id)
            .bind(environment)
            .bind(before)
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
        artifact_sha256: Option<&str>,
    ) -> Result<Option<CiDeployment>, PipelineControlError> {
        if !matches!(state, "in_progress" | "success" | "failed") {
            return Err(anyhow!("invalid executor state").into());
        }
        let sql = format!(
            "UPDATE deployments SET state = $1, log_url = COALESCE(NULLIF($2, ''), log_url),
                 updated_at = $3, finished_at = COALESCE(NULLIF(finished_at, ''), $4)
             WHERE repo_id = $5 AND id = $6 AND pipeline_id IS NULL AND (state = 'in_progress' OR state = $1)
             AND (artifact_id IS NULL OR ($7 AND ($1 <> 'success' OR artifact_sha256 = $8)))
             RETURNING {DEPLOYMENT_COLUMNS}"
        );
        let at = now();
        let finished = if state == "in_progress" { "" } else { &at };
        let (mut tx, admin) = self.begin_pipeline_control(repo, request.actor).await?;
        let deployment: Option<CiDeployment> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(state)
                .bind(log_url)
                .bind(&at)
                .bind(finished)
                .bind(repo.id)
                .bind(id)
                .bind(admin)
                .bind(artifact_sha256),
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
               AND ($1 = 'rejected' OR pipeline_id IS NULL OR EXISTS (
                   SELECT 1 FROM pipelines p WHERE p.id = deployments.pipeline_id
                     AND p.repo_id = $6 AND {DISPATCHABLE_RUNNER_PIPELINE}))
             RETURNING {DEPLOYMENT_COLUMNS}"
        );
        let wake = format!(
            "UPDATE pipelines AS p SET dispatch_ready = 1
             WHERE p.id = (SELECT pipeline_id FROM deployments WHERE id = $1 AND repo_id = $2 AND state = 'pending')
                 AND p.repo_id = $2 AND {DISPATCHABLE_RUNNER_PIPELINE}"
        );
        let at = now();
        let (state, action, finished) = if approve {
            ("in_progress", "deployment.approve", "")
        } else {
            ("rejected", "deployment.reject", at.as_str())
        };
        let mut tx = self.begin_deployment_change(repo, request, true).await?;
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(wake))
                .bind(id)
                .bind(repo.id),
            execute
        )
        .context("wake pipeline after deployment approval")?;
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
        let Some(resolved) = &deployment else {
            return Ok(None);
        };
        if approve {
            require_idle(&mut tx, resolved.environment_id, id).await?;
        }
        if resolved.artifact_id.is_some() {
            queue_deployment_event(&mut tx, repo, &format!("deployment.{state}"), resolved).await?;
        }
        record_audit(
            &mut tx,
            repo,
            request,
            action,
            json!({"id": id, "gitops_revision": resolved.gitops_revision}),
        )
        .await?;
        tx.commit().await?;
        if resolved.pipeline_id.is_some() {
            self.runner_dispatch.notify_one();
        }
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
