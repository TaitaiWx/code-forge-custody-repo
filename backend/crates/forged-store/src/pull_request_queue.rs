use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    AccountCredential, CiRequestContext, PipelineControlError, Pool, PullRequest, PullRequestError,
    ReadableRepository, Repository, SecretProtectionMode, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    discussion_notifications::CAN_WRITE_DISCUSSION,
    lfs_write::{UploadTransaction, storage_query},
    pull_request_reviews::codeowners::CODEOWNER_GROUP_SCOPE,
    pull_requests::lock_pull_request,
    push_policy::{APPROVAL_SCOPE, branch_pattern_matches, quarantined_write_policy_matches},
    push_secrets::{REPOSITORY_POLICY, RepositoryPolicy},
};

pub struct DirectMergePlan {
    pub request: PullRequest,
    pub require_codeowner_review: bool,
    pub approval_root: Option<i64>,
    pub queued: bool,
    pub secret_mode: SecretProtectionMode,
    pub storage_limit: i64,
}

const SETTINGS: &str =
    "SELECT branch, workflow, dependency_scan_job, sast_scan_job FROM merge_queue_settings";
const ENTRY: &str = "SELECT q.id, p.number AS pr_number, q.target_branch, q.head_sha, q.base_sha,
    q.candidate_sha, q.workflow, q.pipeline_id, q.status, q.reason, q.created_at
    FROM merge_queue_entries q JOIN pull_requests p ON p.id = q.pr_id AND p.repo_id = q.repo_id";
const LATEST: &str = "WHERE q.repo_id = $1 AND q.pr_id = $2 ORDER BY q.id DESC LIMIT 1";
const ACTIVE: &str = "status IN ('queued','checking')";

#[derive(sqlx::FromRow)]
struct MergeSnapshot {
    #[sqlx(flatten)]
    request: PullRequest,
    #[sqlx(flatten)]
    policy: RepositoryPolicy,
    workflow: Option<String>,
    active: bool,
    has_protections: bool,
}

impl MergeSnapshot {
    fn requires_queue(&self) -> bool {
        self.active
            || self
                .workflow
                .as_ref()
                .is_some_and(|workflow| !workflow.is_empty())
    }
}

fn merge_snapshot_sql(lock: &str) -> String {
    format!(
        "WITH requested AS ({} WHERE p.repo_id = $1 AND p.number = $2{lock}),
            policy AS ({REPOSITORY_POLICY}),
            snapshot AS (
                SELECT requested.*, policy.*, settings.workflow,
                    EXISTS(SELECT 1 FROM branch_protections WHERE repo_id = $1) AS has_protections,
                    EXISTS(SELECT 1 FROM merge_queue_entries
                        WHERE repo_id = $1 AND pr_id = requested.id AND {ACTIVE}) AS active
                FROM requested CROSS JOIN policy
                LEFT JOIN merge_queue_settings settings
                    ON settings.repo_id = $1 AND settings.branch = requested.target_branch
            )",
        crate::pull_requests::SELECT_PR,
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct MergeQueueSetting {
    pub branch: String,
    pub workflow: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dependency_scan_job: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sast_scan_job: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct MergeQueueEntry {
    pub id: i64,
    pub pr_number: i64,
    pub target_branch: String,
    pub head_sha: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_sha: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub candidate_sha: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workflow: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline_id: Option<i64>,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    pub created_at: String,
}

impl MergeQueueEntry {
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "checking")
    }
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct OrganizationApprovals {
    pub required: i64,
    pub approved: i64,
}

#[derive(sqlx::FromRow)]
struct CodeownerApproval {
    user_id: i64,
    principal: String,
    administrator: bool,
}

pub struct CodeownerAssignment {
    pub pattern: String,
    pub required: usize,
    pub owners: Vec<String>,
}

pub struct CodeownerRequirements {
    pub administrator: bool,
    pub assignments: Vec<CodeownerAssignment>,
}

#[derive(Debug)]
pub enum MergeQueueError {
    Repository(PipelineControlError),
    PullRequest(PullRequestError),
    CredentialRevoked,
    QueueChanged,
    NotReady,
    AlreadyPublished,
    MergeBlocked(String),
    Unavailable(anyhow::Error),
}

impl From<PipelineControlError> for MergeQueueError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<PullRequestError> for MergeQueueError {
    fn from(error: PullRequestError) -> Self {
        Self::PullRequest(error)
    }
}

impl From<anyhow::Error> for MergeQueueError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for MergeQueueError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

#[derive(Clone, Debug, Default, sqlx::FromRow)]
pub struct MergeReviewProtection {
    pattern: String,
    require_pr: bool,
    pub require_codeowner_review: bool,
    required_approvals: i64,
    dismiss_stale_on_push: bool,
    require_threads_resolved: bool,
}

pub struct QueueMergeCandidate<'a> {
    pub request: &'a PullRequest,
    pub head: &'a str,
    pub advertised_default: bool,
    pub approval_root: Option<i64>,
    pub codeowners: Option<&'a CodeownerRequirements>,
    pub workflow: &'a str,
}

/// Holds the database locks while the verified Git ref is published.
pub struct DirectMergeReservation(
    pub(crate) UploadTransaction,
    Option<(std::sync::Arc<crate::PendingReads>, Vec<i64>)>,
);

impl From<UploadTransaction> for DirectMergeReservation {
    fn from(tx: UploadTransaction) -> Self {
        Self(tx, None)
    }
}

#[derive(Clone, Copy)]
pub struct MergeStorageAdmission {
    pub limit: i64,
    pub staged_size: Option<i64>,
}

impl MergeStorageAdmission {
    pub(crate) fn matches(&self, limit: i64, bytes: i64) -> bool {
        self.limit == limit && self.staged_size.is_none_or(|expected| bytes == expected)
    }
}

pub struct DirectMergePolicy<'a> {
    pub source: Option<&'a Repository>,
    pub secret_mode: SecretProtectionMode,
    pub storage: MergeStorageAdmission,
}

impl DirectMergeReservation {
    pub async fn finish(self) -> Result<()> {
        self.0
            .commit()
            .await
            .context("release direct merge reservation")?;
        if let Some((pending, jobs)) = self.1 {
            pending.notify_canceled(jobs);
        }
        Ok(())
    }
}

macro_rules! on_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

mod worker;

pub use worker::{MergeQueueWork, QueuePublication, QueueTerminal, QueueValidationPlan};

impl Store {
    /// Resolve reviewers to current users and same-root groups after excluding
    /// the author and requiring current write permission for this repository.
    async fn pull_request_codeowner_approvals(
        tx: &mut UploadTransaction,
        repo_id: i64,
        pr_id: i64,
        head: &str,
    ) -> Result<Vec<CodeownerApproval>> {
        let sql = format!("{APPROVAL_SCOPE}, eligible AS (
            SELECT u.id, CAST(u.username AS TEXT) AS username,
                (u.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = u.id) OR m.role IN ('owner','admin')) AS administrator
            FROM pr_reviewers v JOIN pull_requests p ON p.id = v.pr_id
            JOIN repos r ON r.id = p.repo_id JOIN users u ON u.id = v.user_id
            LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = u.id
            LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = u.id
            WHERE r.id = $1 AND p.id = $2 AND v.head_sha_when_decided = $3 AND v.state = 'approved'
                AND u.id <> p.author_id AND {CAN_WRITE_DISCUSSION}
        ), {CODEOWNER_GROUP_SCOPE}
        SELECT id AS user_id, username AS principal, COALESCE(administrator, FALSE) AS administrator FROM eligible
        UNION ALL SELECT e.id AS user_id, o.path AS principal, FALSE AS administrator FROM eligible e
            JOIN org_members m ON m.user_id = e.id JOIN scope s ON s.id = m.org_id
            JOIN orgs o ON o.id = s.id WHERE o.path LIKE '%/%'");
        storage_query!(
            tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(pr_id)
                .bind(head),
            fetch_all
        )
        .context("load current code owner approvals")
    }

    pub async fn direct_merge_plan(
        &self,
        repo: i64,
        number: i64,
    ) -> Result<Option<DirectMergePlan>> {
        self.require_write_access()?;
        #[derive(sqlx::FromRow)]
        struct Plan {
            #[sqlx(flatten)]
            snapshot: MergeSnapshot,
            patterns: String,
            storage_limit: i64,
        }
        let patterns = match &self.pool {
            Pool::Sqlite(_) => "json_group_array(pattern)",
            Pool::Postgres(_) => "COALESCE(CAST(json_agg(pattern) AS TEXT), '[]')",
        };
        let sql = format!(
            "{},
                quota AS ({})
             SELECT snapshot.*, quota.storage_limit,
                (SELECT {patterns} FROM branch_protections
                    WHERE repo_id = $1 AND require_codeowner_review <> 0) AS patterns
             FROM snapshot CROSS JOIN quota",
            merge_snapshot_sql(""),
            crate::push_policy::merge_storage_sql(""),
        );
        let row: Option<Plan> = on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo)
            .bind(number)
            .fetch_optional(pool)
            .await)
        .context("load direct merge plan")?;
        let Some(row) = row else { return Ok(None) };
        let snapshot = row.snapshot;
        anyhow::ensure!(
            snapshot.policy.valid_root(),
            "repository organization has no approval root"
        );
        let require_codeowner_review = serde_json::from_str::<Vec<String>>(&row.patterns)?
            .iter()
            .any(|pattern| branch_pattern_matches(pattern, &snapshot.request.target_branch));
        Ok(Some(DirectMergePlan {
            queued: snapshot.requires_queue(),
            request: snapshot.request,
            require_codeowner_review,
            approval_root: snapshot.policy.approval_root,
            secret_mode: snapshot.policy.effective_mode()?,
            storage_limit: row.storage_limit,
        }))
    }

    pub async fn merge_queue_setting(
        &self,
        repo_id: i64,
        branch: &str,
    ) -> Result<MergeQueueSetting> {
        let sql = format!("{SETTINGS} WHERE repo_id = $1 AND branch = $2");
        let setting = on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(branch)
            .fetch_optional(pool)
            .await)?;
        Ok(setting.unwrap_or_else(|| MergeQueueSetting {
            branch: branch.into(),
            ..Default::default()
        }))
    }

    pub async fn merge_queue_settings(&self, repo_id: i64) -> Result<Vec<MergeQueueSetting>> {
        let sql = format!("{SETTINGS} WHERE repo_id = $1 ORDER BY branch");
        on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .fetch_all(pool)
            .await)
        .context("load merge queue settings")
    }

    pub async fn latest_merge_queue_entry(
        &self,
        repo_id: i64,
        pr_id: i64,
    ) -> Result<Option<MergeQueueEntry>> {
        let sql = format!("{ENTRY} {LATEST}");
        on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(pr_id)
            .fetch_optional(pool)
            .await)
        .context("load merge queue entry")
    }

    pub async fn list_merge_queue(
        &self,
        repo_id: i64,
        branch: &str,
    ) -> Result<Vec<MergeQueueEntry>> {
        let sql = format!(
            "{ENTRY} WHERE q.repo_id = $1 AND q.target_branch = $2
            ORDER BY CASE WHEN q.{ACTIVE} THEN 0 ELSE 1 END,
                CASE WHEN q.{ACTIVE} THEN q.id ELSE -q.id END LIMIT 100"
        );
        on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(branch)
            .fetch_all(pool)
            .await)
        .context("load merge queue history")
    }

    pub async fn pull_request_organization_approvals(
        &self,
        repo_id: i64,
        pr_id: i64,
        branch: &str,
        head: &str,
        advertised_default: bool,
    ) -> Result<Option<OrganizationApprovals>> {
        let sql = org_approval_sql();
        let approvals: OrganizationApprovals =
            on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(pr_id)
                .bind(branch)
                .bind(head)
                .bind(advertised_default)
                .fetch_one(pool)
                .await)?;
        Ok((approvals.required > 0).then_some(approvals))
    }

    pub async fn merge_review_protection(
        &self,
        repo_id: i64,
        branch: &str,
    ) -> Result<MergeReviewProtection> {
        let rules = on_pool!(self, |pool| sqlx::query_as(MERGE_RULES)
            .bind(repo_id)
            .fetch_all(pool)
            .await)?;
        Ok(effective_protection(rules, branch))
    }

    pub async fn configure_pull_request_queue(
        &self,
        repo: &ReadableRepository,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
        setting: &MergeQueueSetting,
    ) -> Result<(), MergeQueueError> {
        let mut tx = self
            .begin_repository_admin_change(repo, request.actor)
            .await?;
        verify_credential(&mut tx, request, credential).await?;
        if !setting.workflow.is_empty() && repo.is_archived {
            return Err(MergeQueueError::NotReady);
        }
        if setting.workflow.is_empty() {
            storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM merge_queue_settings WHERE repo_id = $1 AND branch = $2")
                    .bind(repo.id)
                    .bind(&setting.branch),
                execute
            )?;
        } else {
            storage_query!(&mut tx, sqlx::query("INSERT INTO merge_queue_settings (repo_id, branch, workflow, dependency_scan_job, sast_scan_job)
                VALUES ($1, $2, $3, $4, $5) ON CONFLICT(repo_id, branch) DO UPDATE SET
                workflow = excluded.workflow, dependency_scan_job = excluded.dependency_scan_job, sast_scan_job = excluded.sast_scan_job")
                .bind(repo.id).bind(&setting.branch).bind(&setting.workflow).bind(&setting.dependency_scan_job).bind(&setting.sast_scan_job), execute)?;
        }
        queue_audit(
            &mut tx,
            repo,
            request,
            "merge_queue.configure",
            json!(setting),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn enqueue_pull_request_merge(
        &self,
        repo: &ReadableRepository,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
        candidate: QueueMergeCandidate<'_>,
    ) -> Result<MergeQueueEntry, MergeQueueError> {
        let (mut tx, _) = self
            .begin_reviewable_repository_change(repo, request.actor)
            .await?;
        verify_credential(&mut tx, request, credential).await?;
        let snapshot = validate_merge_request(&mut tx, repo.id, &candidate).await?;
        if candidate.workflow.is_empty() || snapshot.workflow.as_deref() != Some(candidate.workflow)
        {
            return Err(MergeQueueError::QueueChanged);
        }
        verify_merge_review_gate(&mut tx, &snapshot, &candidate).await?;
        let current = snapshot.request;
        let previous = latest_entry(&mut tx, repo.id, current.id).await?;
        let jobs = if current.source_repo_id.is_some()
            && let Some(entry) = previous.as_ref()
            && entry.is_active()
            && entry.head_sha != candidate.head
        {
            cancel_entry(
                &mut tx,
                repo.id,
                entry,
                "fork branch changed; replaced by the reviewed head",
            )
            .await?
        } else {
            Vec::new()
        };
        let insert = format!("INSERT INTO merge_queue_entries (repo_id, pr_id, queued_by, target_branch, head_sha, created_at)
            VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT(pr_id) WHERE {ACTIVE} DO NOTHING");
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(insert))
                .bind(repo.id)
                .bind(current.id)
                .bind(request.actor.id)
                .bind(&current.target_branch)
                .bind(candidate.head)
                .bind(now()),
            execute
        )?;
        storage_query!(&mut tx, sqlx::query("UPDATE pull_requests SET auto_merge_enabled = 0, auto_merge_style = '',
            auto_merge_by = NULL, auto_merge_title = '', auto_merge_body = '', auto_merge_armed_at = NULL, auto_merge_armed_head_sha = ''
            WHERE id = $1 AND repo_id = $2 AND auto_merge_enabled = 1").bind(current.id).bind(repo.id), execute)?;
        let entry = latest_entry(&mut tx, repo.id, current.id)
            .await?
            .context("missing enqueued pull request")?;
        queue_audit(
            &mut tx,
            repo,
            request,
            "merge_queue.enqueue",
            json!({
                "pull_request": current.number, "entry": entry.id, "head_sha": entry.head_sha,
            }),
        )
        .await?;
        tx.commit().await?;
        self.pending_reads.notify_canceled(jobs);
        Ok(entry)
    }

    pub async fn reserve_direct_pull_request_merge(
        &self,
        repo: &ReadableRepository,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
        candidate: QueueMergeCandidate<'_>,
        policy: DirectMergePolicy<'_>,
    ) -> Result<DirectMergeReservation, MergeQueueError> {
        use crate::repository_change::RepositoryLock;
        let lock = if policy.source.is_none() && policy.storage.staged_size.is_none() {
            RepositoryLock::Shared
        } else {
            RepositoryLock::Exclusive
        };
        let (mut tx, _) = self
            .begin_locked_change(repo, request.actor, false, true, lock)
            .await?;
        verify_credential(&mut tx, request, credential).await?;
        check_direct_pull_request_merge(&mut tx, repo.id, &candidate, policy).await?;
        Ok(tx.into())
    }

    pub async fn remove_queued_pull_request(
        &self,
        repo: &ReadableRepository,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
        pr: &PullRequest,
        published_head: Option<(&str, &str)>,
    ) -> Result<(), MergeQueueError> {
        let (mut tx, writable) = self
            .begin_pull_request_change(repo, request.actor, credential)
            .await?;
        if !writable {
            return Err(PipelineControlError::Forbidden.into());
        }
        let pr = lock_pull_request(&mut tx, repo.id, pr.number).await?;
        let Some(entry) = latest_entry(&mut tx, repo.id, pr.id)
            .await?
            .filter(MergeQueueEntry::is_active)
        else {
            return Ok(());
        };
        if !entry.candidate_sha.is_empty() {
            let Some((branch, head)) = published_head else {
                return Err(MergeQueueError::QueueChanged);
            };
            if branch != entry.target_branch {
                return Err(MergeQueueError::QueueChanged);
            }
            if head == entry.candidate_sha {
                return Err(MergeQueueError::AlreadyPublished);
            }
        }
        let jobs = cancel_entry(
            &mut tx,
            repo.id,
            &entry,
            &format!("removed by {}", request.actor.username),
        )
        .await?;
        queue_audit(
            &mut tx,
            repo,
            request,
            "merge_queue.remove",
            json!({"pull_request": pr.number, "entry": entry.id}),
        )
        .await?;
        tx.commit().await?;
        self.pending_reads.notify_canceled(jobs);
        Ok(())
    }
}

pub(crate) async fn check_direct_pull_request_merge(
    tx: &mut UploadTransaction,
    repo_id: i64,
    candidate: &QueueMergeCandidate<'_>,
    policy: DirectMergePolicy<'_>,
) -> Result<(), MergeQueueError> {
    let snapshot = validate_merge_request(tx, repo_id, candidate).await?;
    let current = &snapshot.request;
    if current.source_repo_id.is_none() && current.source_branch.starts_with("refs/forks/") {
        return Err(MergeQueueError::NotReady);
    }
    lock_source(tx, repo_id, current.source_repo_id, policy.source).await?;
    if snapshot.requires_queue() {
        return Err(MergeQueueError::MergeBlocked(
            "target branch requires the merge queue".into(),
        ));
    }
    verify_merge_publication_policy(tx, &snapshot, policy.secret_mode, policy.storage).await?;
    verify_merge_review_gate(tx, &snapshot, candidate).await
}

pub(crate) async fn lock_source(
    tx: &mut UploadTransaction,
    target: i64,
    current: Option<i64>,
    observed: Option<&Repository>,
) -> Result<(), MergeQueueError> {
    let Some((source, proof)) = current.zip(observed) else {
        return if current.is_none() && observed.is_none() {
            Ok(())
        } else {
            Err(MergeQueueError::QueueChanged)
        };
    };
    if target == source || source != proof.id {
        return Err(MergeQueueError::QueueChanged);
    }
    let lock = tx.locking_sql("", " FOR SHARE OF r");
    let sql = format!(
        "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name
        FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
        WHERE r.id = $1 AND r.deleted_at = ''{lock}"
    );
    let active: Option<(String, String)> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(source),
        fetch_optional
    )?;
    if !active.is_some_and(|(namespace, name)| namespace == proof.namespace && name == proof.name) {
        return Err(MergeQueueError::QueueChanged);
    }
    Ok(())
}

async fn verify_merge_publication_policy(
    tx: &mut UploadTransaction,
    snapshot: &MergeSnapshot,
    expected_secret_mode: SecretProtectionMode,
    storage: MergeStorageAdmission,
) -> Result<(), MergeQueueError> {
    let repo_id = snapshot.request.repo_id;
    let matches = if snapshot.policy.org_id.is_none() {
        let sql = crate::push_policy::merge_storage_sql(tx.locking_sql("", " FOR SHARE"));
        let (limit, bytes) = storage_query!(
            tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo_id),
            fetch_one
        )?;
        snapshot.policy.effective_mode()? == expected_secret_mode && storage.matches(limit, bytes)
    } else {
        quarantined_write_policy_matches(tx, repo_id, expected_secret_mode, storage).await?
    };
    if !matches {
        return Err(MergeQueueError::QueueChanged);
    }
    Ok(())
}

async fn validate_merge_request(
    tx: &mut UploadTransaction,
    repo_id: i64,
    candidate: &QueueMergeCandidate<'_>,
) -> Result<MergeSnapshot, MergeQueueError> {
    let request = candidate.request;
    let sql = merge_snapshot_sql(tx.locking_sql("", " FOR UPDATE OF p"));
    let snapshot: MergeSnapshot = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{sql} SELECT * FROM snapshot")))
            .bind(repo_id)
            .bind(request.number),
        fetch_optional
    )?
    .ok_or(PullRequestError::NotFound)?;
    let current = &snapshot.request;
    if (
        current.id,
        &current.source_branch,
        &current.target_branch,
        current.source_repo_id,
    ) != (
        request.id,
        &request.source_branch,
        &request.target_branch,
        request.source_repo_id,
    ) {
        return Err(MergeQueueError::QueueChanged);
    }
    if current.state != "open" || current.is_draft || current.source_branch == current.target_branch
    {
        return Err(MergeQueueError::NotReady);
    }
    if snapshot.policy.approval_root != candidate.approval_root || !snapshot.policy.valid_root() {
        return Err(MergeQueueError::QueueChanged);
    }
    Ok(snapshot)
}

async fn verify_credential(
    tx: &mut UploadTransaction,
    request: &CiRequestContext<'_>,
    credential: AccountCredential<'_>,
) -> Result<(), MergeQueueError> {
    if !lock_account_credential(tx, request.actor.id, credential).await? {
        return Err(MergeQueueError::CredentialRevoked);
    }
    Ok(())
}

async fn latest_entry(
    tx: &mut UploadTransaction,
    repo_id: i64,
    pr_id: i64,
) -> Result<Option<MergeQueueEntry>> {
    let sql = format!("{ENTRY} {LATEST}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(pr_id),
        fetch_optional
    )
    .context("load pending queue entry")
}

async fn cancel_entry(
    tx: &mut UploadTransaction,
    repo_id: i64,
    entry: &MergeQueueEntry,
    reason: &str,
) -> Result<Vec<i64>> {
    let mut jobs = Vec::new();
    if let Some(pipeline_id) = entry.pipeline_id {
        let ended_at = now();
        let canceled: Option<i64> = storage_query!(&mut *tx, sqlx::query_scalar("UPDATE pipelines
            SET status = 'canceled', finished_at = $3, dispatch_ready = 0, dispatch_token = '', dispatch_until = 0
            WHERE id = $1 AND repo_id = $2 AND trigger = 'merge_queue'
                AND EXISTS (SELECT 1 FROM merge_queue_entries q WHERE q.id = $4 AND q.repo_id = $2 AND q.pipeline_id = $1)
                AND status IN ('pending', 'running', 'awaiting_approval') RETURNING id")
            .bind(pipeline_id).bind(repo_id).bind(&ended_at).bind(entry.id), fetch_optional)?;
        if canceled.is_some() {
            jobs = tx.cancel_active_jobs(pipeline_id, &ended_at).await?;
        }
    }
    let sql = format!(
        "UPDATE merge_queue_entries SET status = 'canceled', reason = $3, cleanup_pending = 1
        WHERE id = $1 AND repo_id = $2 AND {ACTIVE}"
    );
    storage_query!(
        tx,
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(entry.id)
            .bind(repo_id)
            .bind(reason),
        execute
    )
    .context("cancel merge queue entry")?;
    Ok(jobs)
}

const MERGE_RULES: &str = "SELECT pattern, require_pr <> 0 AS require_pr,
    require_codeowner_review <> 0 AS require_codeowner_review, required_approvals,
    dismiss_stale_on_push <> 0 AS dismiss_stale_on_push, require_threads_resolved <> 0 AS require_threads_resolved
    FROM branch_protections WHERE repo_id = $1 ORDER BY pattern";

fn effective_protection(rules: Vec<MergeReviewProtection>, branch: &str) -> MergeReviewProtection {
    let mut matches = rules
        .into_iter()
        .filter(|rule| branch_pattern_matches(&rule.pattern, branch));
    let mut effective = matches.next().unwrap_or_default();
    for rule in matches {
        effective.require_codeowner_review |= rule.require_codeowner_review;
        effective.required_approvals = effective.required_approvals.max(rule.required_approvals);
    }
    effective.require_pr |= effective.required_approvals > 0;
    effective
}

fn org_approval_sql() -> String {
    format!("{APPROVAL_SCOPE}
        SELECT CAST(COALESCE((SELECT MAX(p.required_approvals) FROM approval_groups g
            JOIN group_merge_approvals p ON p.org_id = g.id
            WHERE p.branch = $3 OR (p.branch = '' AND ($5 OR (SELECT default_branch FROM target) = $3))), 0) AS BIGINT) AS required,
        (SELECT COUNT(*) FROM pr_reviewers rv JOIN pull_requests pr ON pr.id = rv.pr_id
            JOIN users u ON u.id = rv.user_id JOIN target t ON t.id = pr.repo_id
            WHERE pr.id = $2 AND rv.state = 'approved' AND rv.head_sha_when_decided = $4
            AND rv.user_id <> pr.author_id AND u.deleted_at = '' AND u.retired_at = ''
            AND EXISTS (SELECT 1 FROM approval_groups g JOIN org_members m ON m.org_id = g.id WHERE m.user_id = rv.user_id)
            AND (u.is_admin <> 0 OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = t.org_id
                AND m.user_id = rv.user_id AND m.role IN ('owner','admin','member'))
                OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = t.id
                  AND c.user_id = rv.user_id AND c.perm IN ('admin','write')))) AS approved")
}

async fn verify_merge_review_gate(
    tx: &mut UploadTransaction,
    snapshot: &MergeSnapshot,
    candidate: &QueueMergeCandidate<'_>,
) -> Result<(), MergeQueueError> {
    use MergeQueueError::MergeBlocked;
    let pr = &snapshot.request;
    let repo_id = pr.repo_id;
    let protection = if snapshot.has_protections {
        let rules = storage_query!(
            &mut *tx,
            sqlx::query_as(MERGE_RULES).bind(repo_id),
            fetch_all
        )?;
        effective_protection(rules, &pr.target_branch)
    } else {
        MergeReviewProtection::default()
    };
    let organization = candidate.approval_root.is_some();
    if organization || protection.require_pr || protection.require_codeowner_review {
        lock_merge_review_access(tx, repo_id, pr.id, organization).await?;
    }
    if organization {
        let org_sql = org_approval_sql();
        let org: OrganizationApprovals = storage_query!(
            &mut *tx,
            sqlx::query_as(sqlx::AssertSqlSafe(org_sql))
                .bind(repo_id)
                .bind(pr.id)
                .bind(&pr.target_branch)
                .bind(candidate.head)
                .bind(candidate.advertised_default),
            fetch_one
        )?;
        if org.approved < org.required {
            return Err(MergeBlocked(format!(
                "need {} organization approvals; have {}",
                org.required, org.approved
            )));
        }
    }
    if protection.require_codeowner_review {
        let requirements = candidate
            .codeowners
            .ok_or_else(|| MergeBlocked("could not verify code owner approvals".into()))?;
        if requirements.administrator || !requirements.assignments.is_empty() {
            let reviewers =
                Store::pull_request_codeowner_approvals(tx, repo_id, pr.id, candidate.head).await?;
            if requirements.administrator
                && !reviewers.iter().any(|reviewer| reviewer.administrator)
            {
                return Err(MergeBlocked(
                    "a repository administrator must approve changes to an unowned CODEOWNERS file"
                        .into(),
                ));
            }
            check_codeowner_approvals(&requirements.assignments, reviewers)?;
        }
    }
    if protection.required_approvals > 0 {
        let count: i64 = storage_query!(
            &mut *tx,
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM pr_reviewers rv
            JOIN users u ON u.id = rv.user_id JOIN repos r ON r.id = $1
            LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = u.id
            LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = u.id
            WHERE rv.pr_id = $2 AND rv.state = 'approved' AND rv.head_sha_when_decided = $3
              AND rv.user_id <> $4 AND u.deleted_at = '' AND u.retired_at = ''
              AND (u.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = u.id)
                  OR m.role IN ('owner','admin','member') OR c.perm IN ('admin','write'))"
            )
            .bind(repo_id)
            .bind(pr.id)
            .bind(candidate.head)
            .bind(pr.author_id),
            fetch_one
        )?;
        if count < protection.required_approvals {
            return Err(MergeBlocked(format!(
                "need {} approvals; have {count}",
                protection.required_approvals
            )));
        }
    }
    if protection.require_pr {
        let reviewed_head = if protection.dismiss_stale_on_push || pr.source_repo_id.is_some() {
            candidate.head
        } else {
            ""
        };
        let (total, approved, changes): (i64, i64, i64) = storage_query!(&mut *tx, sqlx::query_as("SELECT
            COUNT(CASE WHEN NOT $3 OR required_by_codeowners = 0 THEN 1 END),
            COUNT(CASE WHEN state = 'approved' AND ($2 = '' OR head_sha_when_decided = $2) THEN 1 END),
            COUNT(CASE WHEN state = 'changes_requested' AND ($2 = '' OR head_sha_when_decided = $2) THEN 1 END)
            FROM pr_reviewers WHERE pr_id = $1").bind(pr.id).bind(reviewed_head).bind(protection.require_codeowner_review), fetch_one)?;
        if changes > 0 {
            return Err(MergeBlocked(
                "at least one reviewer requested changes".into(),
            ));
        }
        if total > 0 && approved == 0 {
            return Err(MergeBlocked(
                "at least one reviewer approval required".into(),
            ));
        }
    }
    if protection.require_threads_resolved {
        let count: i64 = storage_query!(tx, sqlx::query_scalar("SELECT COUNT(*) FROM (
            SELECT file, line FROM pr_review_comments WHERE pr_id = $1 AND resolved_at IS NULL GROUP BY file, line) unresolved")
            .bind(pr.id), fetch_one)?;
        if count > 0 {
            return Err(MergeBlocked(format!(
                "{count} unresolved review thread{}",
                if count == 1 { "" } else { "s" }
            )));
        }
    }
    Ok(())
}

/// A queue file serializes review changes, not account deactivation or
/// organization membership edits. Keep every eligible approval's ACL stable
/// through publication. SQLite's immediate write transaction already does so.
async fn lock_merge_review_access(
    tx: &mut UploadTransaction,
    repo_id: i64,
    pr_id: i64,
    organization: bool,
) -> Result<()> {
    let UploadTransaction::Postgres(tx) = tx else {
        return Ok(());
    };
    let reviewers: Vec<i64> = sqlx::query_scalar(
        "SELECT u.id FROM pr_reviewers v JOIN users u ON u.id = v.user_id
        WHERE v.pr_id = $1 ORDER BY u.id FOR SHARE OF v, u",
    )
    .bind(pr_id)
    .fetch_all(&mut **tx)
    .await?;
    if reviewers.is_empty() {
        return Ok(());
    }
    let _: Vec<i64> = sqlx::query_scalar(
        "SELECT c.user_id FROM repo_collaborators c
        JOIN pr_reviewers v ON v.user_id = c.user_id AND v.pr_id = $2
        WHERE c.repo_id = $1 ORDER BY c.user_id FOR SHARE OF c",
    )
    .bind(repo_id)
    .bind(pr_id)
    .fetch_all(&mut **tx)
    .await?;
    if !organization {
        return Ok(());
    }
    let scope = format!(
        "{APPROVAL_SCOPE}, review_orgs(id) AS (
        SELECT id FROM approval_groups WHERE parent_id IS NULL
        UNION SELECT o.id FROM orgs o JOIN review_orgs r ON o.parent_id = r.id
    )"
    );
    let member_lock = format!("{scope} SELECT m.user_id FROM org_members m JOIN review_orgs r ON r.id = m.org_id
        JOIN pr_reviewers v ON v.user_id = m.user_id AND v.pr_id = $2 ORDER BY m.org_id, m.user_id FOR SHARE OF m");
    let _: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(member_lock))
        .bind(repo_id)
        .bind(pr_id)
        .fetch_all(&mut **tx)
        .await?;
    let group_lock = format!("{scope}, reviewer_ancestors(id, parent_id) AS (
        SELECT o.id, o.parent_id FROM orgs o JOIN review_orgs r ON r.id = o.id
        JOIN org_members m ON m.org_id = o.id JOIN pr_reviewers v ON v.user_id = m.user_id AND v.pr_id = $2
        UNION SELECT o.id, o.parent_id FROM orgs o JOIN reviewer_ancestors a ON a.parent_id = o.id
    ) SELECT o.id FROM orgs o JOIN reviewer_ancestors a ON a.id = o.id ORDER BY o.id FOR SHARE OF o");
    let _: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(group_lock))
        .bind(repo_id)
        .bind(pr_id)
        .fetch_all(&mut **tx)
        .await?;
    Ok(())
}

async fn queue_audit(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    request: &CiRequestContext<'_>,
    action: &str,
    detail: Value,
) -> Result<()> {
    storage_query!(tx, sqlx::query("INSERT INTO audit_events
        (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
        VALUES ($1, $2, $3, $4, 'repo', $5, $6, $7, $8, $9)")
        .bind(now()).bind(request.actor.id).bind(&request.actor.username).bind(action).bind(repo.id)
        .bind(format!("{}/{}", repo.namespace, repo.name)).bind(request.ip).bind(request.user_agent).bind(detail.to_string()), execute)
        .context("record merge queue audit")
}

fn check_codeowner_approvals(
    assignments: &[CodeownerAssignment],
    reviewers: Vec<CodeownerApproval>,
) -> Result<(), MergeQueueError> {
    use std::collections::{HashMap, HashSet};
    let mut principals = HashMap::<String, Vec<i64>>::new();
    for reviewer in reviewers {
        let mut name = reviewer.principal;
        if !name.contains('/') {
            name.make_ascii_lowercase();
        }
        principals.entry(name).or_default().push(reviewer.user_id);
    }
    let mut approved = HashSet::new();
    for rule in assignments {
        approved.clear();
        for owner in &rule.owners {
            if let Some(ids) = principals.get(owner) {
                for &id in ids {
                    approved.insert(id);
                    if approved.len() >= rule.required {
                        break;
                    }
                }
            }
            if approved.len() >= rule.required {
                break;
            }
        }
        if approved.len() < rule.required {
            return Err(MergeQueueError::MergeBlocked(format!(
                "code owner approval required for {:?} ({} of {})",
                rule.pattern,
                approved.len(),
                rule.required
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod codeowner_tests {
    use super::*;

    #[test]
    fn each_group_needs_distinct_current_reviewers() {
        let rule = |required, owners: &[&str]| CodeownerAssignment {
            pattern: "backend/".into(),
            required,
            owners: owners.iter().map(|s| s.to_string()).collect(),
        };
        let rules = [rule(2, &["org/dev", "alice"]), rule(1, &["org/security"])];
        let vote = |user_id, name: &str| CodeownerApproval {
            user_id,
            principal: name.into(),
            administrator: false,
        };
        assert!(
            check_codeowner_approvals(
                &rules,
                vec![
                    vote(1, "Alice"),
                    vote(1, "org/dev"),
                    vote(3, "org/security")
                ]
            )
            .is_err()
        );
        assert!(
            check_codeowner_approvals(&rules, vec![vote(1, "Alice"), vote(2, "org/dev")]).is_err()
        );
        check_codeowner_approvals(
            &rules,
            vec![
                vote(1, "Alice"),
                vote(2, "org/dev"),
                vote(3, "org/security"),
            ],
        )
        .unwrap();
    }
}
