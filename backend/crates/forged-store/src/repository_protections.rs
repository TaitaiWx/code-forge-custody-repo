use anyhow::{Context, Result};
use chrono::DateTime;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use crate::{
    CiRequestContext, PipelineControlError, Pool, ReadableRepository, SecretProtectionMode, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_secrets::REPOSITORY_POLICY,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct BranchProtectionRule {
    id: i64,
    pattern: String,
    require_pr: bool,
    block_force_push: bool,
    block_deletion: bool,
    require_codeowner_review: bool,
    required_approvals: i64,
    #[serde(serialize_with = "branch_timestamp")]
    created_at: String,
}

pub struct BranchProtectionUpdate {
    pub pattern: String,
    pub require_pr: bool,
    pub block_force_push: bool,
    pub block_deletion: bool,
    pub require_codeowner_review: Option<bool>,
    pub required_approvals: Option<i64>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TagProtectionAccess {
    Administrators,
    Writers,
    Nobody,
}

impl TagProtectionAccess {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "administrators" => Some(Self::Administrators),
            "writers" => Some(Self::Writers),
            "nobody" => Some(Self::Nobody),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Administrators => "administrators",
            Self::Writers => "writers",
            Self::Nobody => "nobody",
        }
    }
}

#[derive(Serialize, sqlx::FromRow)]
pub struct TagProtectionRule {
    id: i64,
    pub(crate) pattern: String,
    pub(crate) allowed_to_create: String,
    #[serde(serialize_with = "policy_timestamp")]
    created_at: String,
}

#[derive(Serialize)]
pub struct SecretProtectionPolicy {
    mode: SecretProtectionMode,
    inherited_minimum: SecretProtectionMode,
    effective_mode: SecretProtectionMode,
}

impl SecretProtectionPolicy {
    fn from_modes((mode, inherited): (String, String)) -> Result<Self> {
        let mode = SecretProtectionMode::parse(&mode)?;
        let inherited_minimum = SecretProtectionMode::parse(&inherited)?;
        Ok(Self {
            mode,
            inherited_minimum,
            effective_mode: mode.max(inherited_minimum),
        })
    }
}

#[derive(Serialize)]
pub struct SecretProtectionReport {
    #[serde(flatten)]
    policy: SecretProtectionPolicy,
    events: Vec<SecretScanEvent>,
}

#[derive(Serialize)]
struct SecretScanEvent {
    id: i64,
    #[serde(serialize_with = "policy_timestamp")]
    at: String,
    actor: String,
    #[serde(flatten)]
    detail: SecretScanDetail,
}

// Only expose the same redacted fields as Go's secret protection endpoint.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct SecretScanDetail {
    outcome: String,
    origin: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    reason: String,
    findings: Option<Vec<SecretScanFinding>>,
    complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    finding_count: Option<i64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct SecretScanFinding {
    rule: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    object: String,
    kind: String,
    line: i64,
}

fn branch_timestamp<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let timestamp = DateTime::parse_from_rfc3339(value)
        .map(|date| date.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    serializer.serialize_str(timestamp.as_deref().unwrap_or("0001-01-01T00:00:00Z"))
}

fn policy_timestamp<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let timestamp = DateTime::parse_from_rfc3339(value).map(|date| {
        let raw = date.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        let fraction_trimmed = raw.trim_end_matches('0').trim_end_matches('.');
        if date.offset().local_minus_utc() == 0 {
            format!("{fraction_trimmed}Z")
        } else {
            format!("{fraction_trimmed}{}", date.format("%:z"))
        }
    });
    serializer.serialize_str(timestamp.as_deref().unwrap_or("0001-01-01T00:00:00Z"))
}

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

impl Store {
    pub async fn branch_protection_rules(&self, repo_id: i64) -> Result<Vec<BranchProtectionRule>> {
        let sql = "SELECT id, pattern, require_pr <> 0 AS require_pr,
                          block_force_push <> 0 AS block_force_push, block_deletion <> 0 AS block_deletion,
                          require_codeowner_review <> 0 AS require_codeowner_review, required_approvals, created_at
                   FROM branch_protections WHERE repo_id = $1 ORDER BY pattern";
        for_pool!(self, |pool| sqlx::query_as(sql)
            .bind(repo_id)
            .fetch_all(pool)
            .await)
        .context("load branch protections")
    }

    pub async fn save_branch_protection(
        &self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        rule: BranchProtectionUpdate,
    ) -> Result<i64, PipelineControlError> {
        let mut tx = self
            .begin_repository_admin_change(repository, request.actor)
            .await?;
        let id: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO branch_protections
                    (repo_id, pattern, require_pr, block_force_push, block_deletion, created_at,
                     require_codeowner_review, required_approvals)
                 VALUES ($1, $2, $3, $4, $5, $6, COALESCE(CAST($7 AS BIGINT), 0), COALESCE(CAST($8 AS BIGINT), 0))
                 ON CONFLICT (repo_id, pattern) DO UPDATE SET
                    require_pr = excluded.require_pr,
                    block_force_push = excluded.block_force_push,
                    block_deletion = excluded.block_deletion,
                    require_codeowner_review = COALESCE(CAST($7 AS BIGINT), branch_protections.require_codeowner_review),
                    required_approvals = COALESCE(CAST($8 AS BIGINT), branch_protections.required_approvals)
                 RETURNING id",
            )
            .bind(repository.id)
            .bind(&rule.pattern)
            .bind(i64::from(rule.require_pr))
            .bind(i64::from(rule.block_force_push))
            .bind(i64::from(rule.block_deletion))
            .bind(now())
            .bind(rule.require_codeowner_review.map(i64::from))
            .bind(rule.required_approvals),
            fetch_one
        ).context("save branch protection")?;
        audit_repository_change(
            &mut tx,
            repository,
            request,
            "protection.create",
            json!({
                "id": id,
                "pattern": rule.pattern,
                "require_pr": rule.require_pr,
                "block_force_push": rule.block_force_push,
                "block_deletion": rule.block_deletion,
                "require_codeowner_review": rule.require_codeowner_review,
                "required_approvals": rule.required_approvals,
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn delete_branch_protection(
        &self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        id: i64,
    ) -> Result<bool, PipelineControlError> {
        self.delete_protection_rule(
            repository,
            request,
            id,
            "DELETE FROM branch_protections WHERE repo_id = $1 AND id = $2 RETURNING id",
            "protection.delete",
        )
        .await
    }

    pub async fn tag_protection_rules(&self, repo_id: i64) -> Result<Vec<TagProtectionRule>> {
        let sql = "SELECT id, pattern, allowed_to_create, created_at FROM tag_protections
                   WHERE repo_id = $1 ORDER BY pattern";
        for_pool!(self, |pool| sqlx::query_as(sql)
            .bind(repo_id)
            .fetch_all(pool)
            .await)
        .context("load tag protections")
    }

    pub async fn save_tag_protection(
        &self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        pattern: &str,
        access: TagProtectionAccess,
    ) -> Result<i64, PipelineControlError> {
        let mut tx = self
            .begin_repository_admin_change(repository, request.actor)
            .await?;
        let id: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO tag_protections (repo_id, pattern, allowed_to_create, created_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (repo_id, pattern) DO UPDATE SET allowed_to_create = excluded.allowed_to_create
                 RETURNING id",
            )
            .bind(repository.id)
            .bind(pattern)
            .bind(access.as_str())
            .bind(now()),
            fetch_one
        ).context("save tag protection")?;
        audit_repository_change(
            &mut tx,
            repository,
            request,
            "tag_protection.upsert",
            json!({"id": id, "pattern": pattern, "allowed_to_create": access}),
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn delete_tag_protection(
        &self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        id: i64,
    ) -> Result<bool, PipelineControlError> {
        self.delete_protection_rule(
            repository,
            request,
            id,
            "DELETE FROM tag_protections WHERE repo_id = $1 AND id = $2 RETURNING id",
            "tag_protection.delete",
        )
        .await
    }

    async fn delete_protection_rule(
        &self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        id: i64,
        sql: &'static str,
        action: &str,
    ) -> Result<bool, PipelineControlError> {
        let mut tx = self
            .begin_repository_admin_change(repository, request.actor)
            .await?;
        let removed: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sql).bind(repository.id).bind(id),
            fetch_optional
        )
        .context("delete protection rule")?;
        if removed.is_some() {
            audit_repository_change(&mut tx, repository, request, action, json!({"id": id}))
                .await?;
        }
        tx.commit().await?;
        Ok(removed.is_some())
    }

    pub async fn repository_secret_protection_report(
        &self,
        repo_id: i64,
    ) -> Result<SecretProtectionReport> {
        let modes = for_pool!(self, |pool| sqlx::query_as(REPOSITORY_POLICY)
            .bind(repo_id)
            .fetch_one(pool)
            .await)
        .context("load repository secret protection")?;
        let policy = SecretProtectionPolicy::from_modes(modes)?;
        let sql = "SELECT id, ts, actor_name, detail FROM audit_events
                   WHERE action = 'repo.secret_scan' AND target_type = 'repo' AND target_id = $1
                   ORDER BY id DESC LIMIT 30";
        let rows: Vec<(i64, String, String, String)> = for_pool!(self, |pool| sqlx::query_as(sql)
            .bind(repo_id)
            .fetch_all(pool)
            .await)
        .context("load secret scan history")?;
        let events = rows
            .into_iter()
            .filter_map(|(id, at, actor, detail)| {
                let detail = serde_json::from_str::<Option<SecretScanDetail>>(&detail)
                    .ok()?
                    .unwrap_or_default();
                Some(SecretScanEvent {
                    id,
                    at,
                    actor,
                    detail,
                })
            })
            .collect();
        Ok(SecretProtectionReport { policy, events })
    }

    pub async fn save_repository_secret_protection(
        &self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        mode: SecretProtectionMode,
    ) -> Result<SecretProtectionPolicy, PipelineControlError> {
        let mut tx = self
            .begin_repository_admin_change(repository, request.actor)
            .await?;
        if mode == SecretProtectionMode::Disabled {
            storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM repo_secret_protection WHERE repo_id = $1")
                    .bind(repository.id),
                execute
            )
            .context("remove repository secret protection override")?;
        } else {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO repo_secret_protection (repo_id, mode) VALUES ($1, $2)
                     ON CONFLICT (repo_id) DO UPDATE SET mode = excluded.mode"
                )
                .bind(repository.id)
                .bind(mode.as_str()),
                execute
            )
            .context("save repository secret protection override")?;
        }
        audit_repository_change(
            &mut tx,
            repository,
            request,
            "repo.secret_protection.configure",
            json!({"mode": mode}),
        )
        .await?;
        let modes = storage_query!(
            &mut tx,
            sqlx::query_as(REPOSITORY_POLICY).bind(repository.id),
            fetch_one
        )
        .context("load repository secret protection")?;
        let policy = SecretProtectionPolicy::from_modes(modes)?;
        tx.commit().await?;
        Ok(policy)
    }
}

pub(crate) async fn audit_repository_change(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    request: &CiRequestContext<'_>,
    action: &str,
    detail: Value,
) -> Result<()> {
    audit_repository_event(
        tx,
        repo.id,
        &format!("{}/{}", repo.namespace, repo.name),
        request,
        action,
        &detail.to_string(),
    )
    .await
}

pub(crate) async fn audit_repository_event(
    tx: &mut UploadTransaction,
    repo_id: i64,
    target_name: &str,
    request: &CiRequestContext<'_>,
    action: &str,
    detail: &str,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events
                (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
             VALUES ($1, $2, $3, $4, 'repo', $5, $6, $7, $8, $9)"
        )
        .bind(now())
        .bind(request.actor.id)
        .bind(&request.actor.username)
        .bind(action)
        .bind(repo_id)
        .bind(target_name)
        .bind(request.ip)
        .bind(request.user_agent)
        .bind(detail),
        execute
    ).context("record repository audit")?;
    Ok(())
}
