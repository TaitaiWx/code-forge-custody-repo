use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::json;

use crate::{
    AccountCredential, DirectMergePolicy, DirectMergeReservation, Identity, MergeQueueError,
    PipelineControlError, Pool, QueueMergeCandidate, ReadableRepository, Repository, Store,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_request_queue::{check_direct_pull_request_merge, lock_source},
    push_ci::pipeline_branch_reference,
    webhooks::enqueue_webhooks_in_transaction,
};

use super::{PullRequest, PullRequestError, lock_pull_request};

// Requests without a pinned head await confirmation from a repository writer.
const NATIVE_AUTO_MERGE_ARM: &str = "(
        (p.source_repo_id IS NULL AND SUBSTR(p.source_branch, 1, 11) <> 'refs/forks/')
        OR (p.source_repo_id > 0 AND p.source_repo_id <> p.repo_id
            AND SUBSTR(p.source_branch, 1, 11) = 'refs/forks/')
    )
    AND p.source_branch <> '' AND p.target_branch <> '' AND p.source_branch <> p.target_branch
    AND p.auto_merge_by > 0 AND p.auto_merge_armed_at IS NOT NULL
    AND LENGTH(p.auto_merge_armed_head_sha) = 40
    AND p.auto_merge_style IN ('', 'ff', 'squash', 'rebase')";

const ARMED_FIELDS: &str = "p.id, p.repo_id, p.number, p.source_branch, p.target_branch,
    p.source_repo_id, p.auto_merge_by AS actor_id, p.auto_merge_style AS style, p.auto_merge_title AS title,
    p.auto_merge_body AS body, p.auto_merge_armed_at AS armed_at,
    p.auto_merge_armed_head_sha AS head_sha";

const CLEAR_ARM: &str = "UPDATE pull_requests SET auto_merge_enabled = 0, auto_merge_style = '',
    auto_merge_by = NULL, auto_merge_title = '', auto_merge_body = '', auto_merge_armed_at = NULL,
    auto_merge_armed_head_sha = '' WHERE id = $1 AND repo_id = $2";

pub struct AutoMergeSettings<'a> {
    pub style: Option<&'a str>,
    pub title: Option<&'a str>,
    pub body: Option<&'a str>,
    pub head_sha: &'a str,
    pub expected_head: Option<&'a str>,
    pub confirm: bool,
    pub source: Option<&'a Repository>,
}

pub enum AutoMergeArmOutcome {
    Armed { style: String },
    ConfirmationRequired,
    HeadChanged,
    RequestChanged,
}

#[derive(sqlx::FromRow)]
struct UnconfirmedArm {
    style: String,
    title: String,
    body: String,
}

/// An observed database arm. The worker must prove the exact same arm and its
/// actor's current write permission before it may advance a Git reference.
#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct ArmedPullRequest {
    id: i64,
    repo_id: i64,
    number: i64,
    source_branch: String,
    target_branch: String,
    source_repo_id: Option<i64>,
    actor_id: i64,
    style: String,
    title: String,
    body: String,
    armed_at: String,
    head_sha: String,
}

impl ArmedPullRequest {
    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn repo_id(&self) -> i64 {
        self.repo_id
    }

    pub fn pr_number(&self) -> i64 {
        self.number
    }

    pub fn head_sha(&self) -> &str {
        &self.head_sha
    }

    pub fn style(&self) -> &str {
        if self.style.is_empty() {
            "ff"
        } else {
            &self.style
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &str {
        &self.body
    }
}

impl Store {
    pub async fn arm_pull_request_auto_merge(
        &self,
        repo: &ReadableRepository,
        observed: &PullRequest,
        actor: &Identity,
        credential: AccountCredential<'_>,
        settings: AutoMergeSettings<'_>,
    ) -> Result<AutoMergeArmOutcome, MergeQueueError> {
        let (mut tx, writable) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        if !writable {
            return Err(PipelineControlError::Forbidden.into());
        }
        let current = lock_pull_request(&mut tx, repo.id, observed.number).await?;
        if current.id != observed.id
            || current.source_branch != observed.source_branch
            || current.target_branch != observed.target_branch
            || current.source_repo_id != observed.source_repo_id
        {
            return Err(MergeQueueError::QueueChanged);
        }
        if !native_branches(&current) || !valid_head(settings.head_sha) {
            return Err(MergeQueueError::NotReady);
        }
        let previous: Option<UnconfirmedArm> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT auto_merge_style AS style, auto_merge_title AS title,
                auto_merge_body AS body FROM pull_requests
                WHERE id = $1 AND auto_merge_enabled = 1 AND auto_merge_armed_head_sha = ''"
            )
            .bind(current.id),
            fetch_optional
        )?;
        if settings.confirm && previous.is_none() {
            return Ok(AutoMergeArmOutcome::RequestChanged);
        }
        let expected_head = settings.expected_head.filter(|head| !head.is_empty());
        if previous.is_some() && expected_head.is_none() {
            return Ok(AutoMergeArmOutcome::ConfirmationRequired);
        }
        if expected_head.is_some_and(|expected| expected != settings.head_sha) {
            return Ok(AutoMergeArmOutcome::HeadChanged);
        }
        let style = settings
            .style
            .or(previous.as_ref().map(|arm| arm.style.as_str()))
            .filter(|style| !style.is_empty())
            .unwrap_or("ff");
        let title = settings
            .title
            .or(previous.as_ref().map(|arm| arm.title.as_str()))
            .unwrap_or_default();
        let body = settings
            .body
            .or(previous.as_ref().map(|arm| arm.body.as_str()))
            .unwrap_or_default();
        if !matches!(style, "ff" | "squash" | "rebase")
            || title.contains('\0')
            || body.contains('\0')
        {
            return Err(MergeQueueError::NotReady);
        }
        lock_source(&mut tx, repo.id, current.source_repo_id, settings.source).await?;
        let queued: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (
            SELECT 1 FROM merge_queue_settings WHERE repo_id = $1 AND branch = $2 AND workflow <> ''
            UNION ALL SELECT 1 FROM merge_queue_entries WHERE repo_id = $1 AND pr_id = $3
                AND status IN ('queued', 'checking'))"
            )
            .bind(repo.id)
            .bind(&current.target_branch)
            .bind(current.id),
            fetch_one
        )?;
        if queued {
            return Err(MergeQueueError::MergeBlocked(
                "target branch requires the merge queue".into(),
            ));
        }
        storage_query!(&mut tx, sqlx::query("UPDATE pull_requests SET auto_merge_enabled = 1,
            auto_merge_style = $1, auto_merge_by = $2, auto_merge_title = $3, auto_merge_body = $4,
            auto_merge_armed_at = $5, auto_merge_armed_head_sha = $6 WHERE id = $7 AND repo_id = $8")
            .bind(style).bind(actor.id).bind(title).bind(body).bind(now())
            .bind(settings.head_sha).bind(current.id).bind(repo.id), execute)?;
        enqueue_webhooks_in_transaction(
            &mut tx,
            repo.id,
            "pr.auto_merge.enabled",
            &json!({
                "pr": current,
                "style": style,
                "armed_by": actor.username,
                "head_sha": settings.head_sha,
                "repo": repo_event(repo),
            }),
        )
        .await?;
        tx.commit()
            .await
            .context("save pull request auto-merge arm")?;
        Ok(AutoMergeArmOutcome::Armed {
            style: style.to_owned(),
        })
    }

    pub async fn disarm_pull_request_auto_merge(
        &self,
        repo: &ReadableRepository,
        number: i64,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<(), MergeQueueError> {
        let (mut tx, writable) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        if !writable {
            return Err(PipelineControlError::Forbidden.into());
        }
        let current = lock_pull_request(&mut tx, repo.id, number).await?;
        storage_query!(
            &mut tx,
            sqlx::query(CLEAR_ARM).bind(current.id).bind(repo.id),
            execute
        )?;
        enqueue_webhooks_in_transaction(
            &mut tx,
            repo.id,
            "pr.auto_merge.disabled",
            &json!({
                "pr": current,
                "disabled_by": actor.username,
                "repo": repo_event(repo),
            }),
        )
        .await?;
        tx.commit()
            .await
            .context("clear pull request auto-merge arm")?;
        Ok(())
    }

    pub async fn armed_pull_requests_after(
        &self,
        after: i64,
        limit: i64,
    ) -> Result<Vec<ArmedPullRequest>> {
        let sql = format!(
            "SELECT {ARMED_FIELDS} FROM pull_requests p JOIN repos r ON r.id = p.repo_id
            WHERE p.id > $1 AND r.deleted_at = '' AND r.is_archived = 0
              AND p.state = 'open' AND p.is_draft = 0 AND p.auto_merge_enabled = 1
              AND {NATIVE_AUTO_MERGE_ARM} ORDER BY p.id LIMIT $2"
        );
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(after)
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(after)
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list native auto-merge arms")
    }

    pub async fn auto_merge_arming_actor(
        &self,
        arm: &ArmedPullRequest,
    ) -> Result<Option<Identity>> {
        let sql = format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND {ACTIVE_USER}");
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(arm.actor_id)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(arm.actor_id)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read auto-merge arming account")
    }

    /// An early filter avoids creating merge objects for non-green CI. The
    /// final reservation reads and locks the applicable pipelines again.
    pub async fn armed_pull_request_pipeline_ready(&self, arm: &ArmedPullRequest) -> Result<bool> {
        let reference = pipeline_branch_reference(&arm.source_branch);
        let latest: Vec<(i64, String)> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(LATEST_WORKFLOW_RUNS)
                    .bind(arm.repo_id)
                    .bind(&arm.head_sha)
                    .bind(reference.as_ref())
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(LATEST_WORKFLOW_RUNS)
                    .bind(arm.repo_id)
                    .bind(&arm.head_sha)
                    .bind(reference.as_ref())
                    .fetch_all(pool)
                    .await
            }
        }
        .context("read workflow results for auto-merge")?;
        Ok(green(&latest))
    }

    pub async fn dismiss_advanced_auto_merge(
        &self,
        repo: &ReadableRepository,
        arm: &ArmedPullRequest,
        observed_head: &str,
    ) -> Result<(), MergeQueueError> {
        if repo.id != arm.repo_id || !valid_head(observed_head) || observed_head == arm.head_sha {
            return Err(MergeQueueError::QueueChanged);
        }
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin stale auto-merge dismissal")?;
        let current = lock_pull_request(&mut tx, repo.id, arm.number).await?;
        if current.id != arm.id || !native_branches(&current) || !arm_matches(&mut tx, arm).await? {
            return Err(MergeQueueError::QueueChanged);
        }
        storage_query!(
            &mut tx,
            sqlx::query(CLEAR_ARM).bind(arm.id).bind(repo.id),
            execute
        )?;
        enqueue_webhooks_in_transaction(
            &mut tx,
            repo.id,
            "pr.auto_merge.dismissed",
            &json!({
                "pr": current,
                "reason": "source branch advanced past armed head",
            }),
        )
        .await?;
        tx.commit()
            .await
            .context("commit stale auto-merge dismissal")?;
        Ok(())
    }

    pub async fn reserve_armed_pull_request_merge(
        &self,
        repo: &ReadableRepository,
        arm: &ArmedPullRequest,
        actor: &Identity,
        candidate: QueueMergeCandidate<'_>,
        policy: DirectMergePolicy<'_>,
    ) -> Result<DirectMergeReservation, MergeQueueError> {
        if actor.id != arm.actor_id
            || repo.id != arm.repo_id
            || candidate.request.id != arm.id
            || candidate.request.number != arm.number
            || candidate.head != arm.head_sha
            || candidate.request.source_branch != arm.source_branch
            || candidate.request.target_branch != arm.target_branch
            || candidate.request.source_repo_id != arm.source_repo_id
            || !valid_head(candidate.head)
        {
            return Err(MergeQueueError::QueueChanged);
        }
        let (mut tx, _) = self.begin_reviewable_repository_change(repo, actor).await?;
        if !arm_matches(&mut tx, arm).await? {
            return Err(MergeQueueError::QueueChanged);
        }
        let reference = pipeline_branch_reference(&arm.source_branch);
        let tail = tx.locking_sql("", " FOR SHARE OF p");
        let sql = format!("{LATEST_WORKFLOW_RUNS}{tail}");
        let latest: Vec<(i64, String)> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(candidate.head)
                .bind(reference.as_ref()),
            fetch_all
        )?;
        if !green(&latest) {
            return Err(MergeQueueError::NotReady);
        }
        if let Pool::Postgres(pool) = &self.pool {
            // A repeatable-read snapshot may predate a pipeline inserted by the
            // transaction that just released our repository lock. New pipelines
            // serialize on that lock. Compare the locked rows with a fresh
            // snapshot before publication.
            let fresh: Vec<(i64, String)> = tokio::time::timeout(
                Duration::from_secs(2),
                sqlx::query_as(LATEST_WORKFLOW_RUNS)
                    .bind(repo.id)
                    .bind(candidate.head)
                    .bind(reference.as_ref())
                    .fetch_all(pool),
            )
            .await
            .context("check the current CI pipeline for auto-merge")??;
            if fresh != latest {
                return Err(MergeQueueError::QueueChanged);
            }
        }
        check_direct_pull_request_merge(&mut tx, repo.id, &candidate, policy).await?;
        Ok(DirectMergeReservation(tx))
    }
}

// A retry supersedes its original run, while each workflow and trigger on the
// pinned source branch contributes its own result.
const LATEST_WORKFLOW_RUNS: &str = "
    SELECT p.id, p.status FROM pipelines p JOIN (
        SELECT id, ROW_NUMBER() OVER (
            PARTITION BY trigger, workflow ORDER BY created_at DESC, id DESC
        ) AS position FROM pipelines
        WHERE repo_id = $1 AND commit_sha = $2 AND ref = $3
            AND trigger IN ('push', 'pull_request')
    ) runs ON runs.id = p.id WHERE runs.position = 1 ORDER BY p.id";

fn green(latest: &[(i64, String)]) -> bool {
    latest.iter().all(|(_, status)| status == "success")
}

fn valid_head(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        && value.bytes().any(|byte| byte != b'0')
}

fn native_branches(pr: &PullRequest) -> bool {
    let valid_source = match pr.source_repo_id {
        Some(id) => id > 0 && id != pr.repo_id && pr.source_branch.starts_with("refs/forks/"),
        None => !pr.source_branch.starts_with("refs/forks/"),
    };
    pr.state == "open"
        && !pr.is_draft
        && valid_source
        && !pr.source_branch.is_empty()
        && !pr.target_branch.is_empty()
        && pr.source_branch != pr.target_branch
}

async fn arm_matches(
    tx: &mut UploadTransaction,
    arm: &ArmedPullRequest,
) -> Result<bool, PullRequestError> {
    let tail = tx.locking_sql("", " FOR UPDATE OF p");
    let sql = format!(
        "SELECT {ARMED_FIELDS} FROM pull_requests p WHERE p.id = $1 AND p.repo_id = $2
        AND p.state = 'open' AND p.is_draft = 0 AND p.auto_merge_enabled = 1
        AND {NATIVE_AUTO_MERGE_ARM}{tail}"
    );
    let current: Option<ArmedPullRequest> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(arm.id)
            .bind(arm.repo_id),
        fetch_optional
    )?;
    Ok(current.as_ref() == Some(arm))
}

fn repo_event(repo: &ReadableRepository) -> serde_json::Value {
    json!({"id": repo.id, "name": repo.name, "owner": repo.namespace})
}
