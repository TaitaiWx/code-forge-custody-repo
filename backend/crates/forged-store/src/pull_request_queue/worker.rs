use std::time::Duration;

use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use crate::{
    Identity, PendingPushJob, Pool, ReadableRepository, Repository, Store,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_ci::{QueuePipeline, ensure_dispatch_workspace, queue_pipeline},
    queue_scan_gates::{QueueScanDecision, QueueScanInput, check_reports},
};

use super::{
    DirectMergeReservation, MergeQueueError, MergeQueueSetting, MergeStorageAdmission,
    QueueMergeCandidate, SecretProtectionMode, lock_source, validate_merge_request,
    verify_merge_publication_policy, verify_merge_review_gate,
};

const WORK_COLUMNS: &str = "SELECT q.id, q.repo_id, q.pr_id, p.number AS pr_number, q.queued_by,
    q.target_branch, q.head_sha, q.base_sha, q.candidate_sha, q.workflow, q.pipeline_id, q.status,
    q.created_at, q.started_at, q.cleanup_pending <> 0 AS cleanup
    FROM merge_queue_entries q JOIN pull_requests p ON p.id = q.pr_id AND p.repo_id = q.repo_id";
const WORK_LIMIT: i64 = 64;
const CHECK_TIMEOUT: SignedDuration = SignedDuration::from_hours(2);

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct MergeQueueWork {
    pub id: i64,
    pub repo_id: i64,
    pub pr_id: i64,
    pub pr_number: i64,
    pub queued_by: Option<i64>,
    pub target_branch: String,
    pub head_sha: String,
    pub base_sha: String,
    pub candidate_sha: String,
    pub workflow: String,
    pub pipeline_id: Option<i64>,
    pub status: String,
    pub created_at: String,
    pub started_at: String,
    pub cleanup: bool,
}

impl MergeQueueWork {
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "checking")
    }
}

pub enum QueueTerminal {
    Merged,
    Failed,
    Canceled,
}

impl QueueTerminal {
    fn status(&self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }
}

pub struct QueueValidationPlan<'a> {
    pub base: &'a str,
    pub candidate: &'a str,
    pub setting: &'a MergeQueueSetting,
    pub source: Option<&'a Repository>,
    pub jobs: &'a [PendingPushJob],
    pub secret_mode: SecretProtectionMode,
    pub storage: MergeStorageAdmission,
}

pub struct QueuePublication<'a> {
    pub setting: &'a MergeQueueSetting,
    pub source: Option<&'a Repository>,
    pub secret_mode: SecretProtectionMode,
    pub storage: MergeStorageAdmission,
    pub advisory_source: Option<&'a str>,
    pub rescan_interval: Duration,
}

#[derive(Clone, Copy)]
struct QueuePolicy<'a> {
    setting: &'a MergeQueueSetting,
    source: Option<&'a Repository>,
    secret_mode: SecretProtectionMode,
    storage: MergeStorageAdmission,
}

#[derive(Debug, sqlx::FromRow)]
struct QueueValidationPipeline {
    status: String,
    finished_at: Option<String>,
}

impl QueueValidationPipeline {
    fn decision(&self, start: Timestamp, deadline: Timestamp, now: Timestamp) -> QueueScanDecision {
        use QueueScanDecision::*;
        match self.status.as_str() {
            "success" => match self.finished_at.as_deref().map(str::parse::<Timestamp>) {
                None => Blocked("merge result pipeline has no completion time"),
                Some(Err(_)) => Blocked("merge result pipeline has invalid completion time"),
                Some(Ok(time)) if time < start => {
                    Blocked("merge result pipeline finished before validation started")
                }
                Some(Ok(time)) if time > deadline => Blocked("merge result pipeline timed out"),
                Some(Ok(_)) => Ready,
            },
            "failure" => Blocked("merge result pipeline failure"),
            "canceled" => Blocked("merge result pipeline canceled"),
            _ if now >= deadline => Blocked("merge result pipeline timed out"),
            _ => Waiting,
        }
    }
}

fn validation_window(entry: &MergeQueueWork) -> Result<(Timestamp, Timestamp)> {
    let start = entry
        .started_at
        .parse::<Timestamp>()
        .context("read validation start")?;
    Ok((start, start.checked_add(CHECK_TIMEOUT)?))
}

async fn check_locked_validation(
    tx: &mut UploadTransaction,
    input: QueueScanInput<'_>,
) -> Result<QueueScanDecision, MergeQueueError> {
    let pipeline = locked_pipeline(tx, input.entry).await?;
    let (start, deadline) = validation_window(input.entry)?;
    let decision = pipeline.decision(start, deadline, input.now);
    if decision != QueueScanDecision::Ready {
        return Ok(decision);
    }
    Ok(check_reports(tx, input, deadline).await?)
}

const PIPELINE: &str = "SELECT status, finished_at FROM pipelines WHERE id = $1 AND repo_id = $2
    AND commit_sha = $3 AND workflow_sha = $4 AND workflow = $5 AND ref = $6 AND trigger = 'merge_queue'";

impl Store {
    /// Pick only one active entry per target. Deleted or archived repositories
    /// and inactive actors still reach the worker so it can cancel and clean up.
    pub async fn merge_queue_work(&self, limit: i64) -> Result<Vec<MergeQueueWork>> {
        let sql = format!(
            "{WORK_COLUMNS} WHERE q.cleanup_pending = 1 OR (q.status IN ('queued','checking')
             AND NOT EXISTS (SELECT 1 FROM merge_queue_entries prior WHERE prior.repo_id = q.repo_id
                AND prior.target_branch = q.target_branch AND prior.id < q.id
                AND prior.status IN ('queued','checking'))) ORDER BY q.checked_at, q.id LIMIT $1"
        );
        let limit = limit.clamp(1, WORK_LIMIT);
        on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("load merge queue work")
    }

    pub async fn load_merge_queue_work(&self, id: i64) -> Result<Option<MergeQueueWork>> {
        let sql = format!("{WORK_COLUMNS} WHERE q.id = $1");
        on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(pool)
            .await)
        .context("load current merge queue entry")
    }

    pub async fn mark_merge_queue_checked(&self, id: i64) -> Result<()> {
        self.require_write_access()?;
        let at = now();
        on_pool!(self, |pool| sqlx::query(
            "UPDATE merge_queue_entries SET checked_at = $2 WHERE id = $1"
        )
        .bind(id)
        .bind(at)
        .execute(pool)
        .await
        .map(|_| ()))
        .context("record merge queue check")
    }

    pub async fn merge_queue_actor(&self, entry: &MergeQueueWork) -> Result<Option<Identity>> {
        let Some(id) = entry.queued_by.filter(|id| *id > 0) else {
            return Ok(None);
        };
        let sql = format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND {ACTIVE_USER}");
        on_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(pool)
            .await)
        .context("resolve merge queue actor")
    }

    /// An entry's pipeline ID alone is not proof that CI checked its result.
    pub async fn merge_queue_scan_gates(
        &self,
        input: QueueScanInput<'_>,
    ) -> Result<QueueScanDecision, MergeQueueError> {
        let entry = input.entry;
        let Some(id) = entry.pipeline_id else {
            return Err(pipeline_mismatch());
        };
        let reference = format!("refs/heads/{}", entry.target_branch);
        let result: Option<QueueValidationPipeline> =
            on_pool!(self, |pool| sqlx::query_as(PIPELINE)
                .bind(id)
                .bind(entry.repo_id)
                .bind(&entry.candidate_sha)
                .bind(&entry.base_sha)
                .bind(&entry.workflow)
                .bind(&reference)
                .fetch_optional(pool)
                .await)?;
        let pipeline = result.ok_or_else(pipeline_mismatch)?;
        let (start, deadline) = validation_window(entry)?;
        let decision = pipeline.decision(start, deadline, input.now);
        if decision != QueueScanDecision::Ready
            || (input.dependency_job.is_empty() && input.sast_job.is_empty())
        {
            return Ok(decision);
        }
        let mut tx = self
            .begin_authorization_snapshot()
            .await
            .context("begin merge queue scan snapshot")?;
        let decision = check_locked_validation(&mut tx, input).await?;
        tx.commit()
            .await
            .context("release merge queue scan gate locks")?;
        Ok(decision)
    }

    /// Hold the authorized queue entry and an uncommitted pipeline until the
    /// caller pins the candidate in Git. A restart cannot expose a job whose
    /// checked-out candidate is not independently reachable yet.
    pub async fn reserve_merge_queue_candidate(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        entry: &MergeQueueWork,
        review: QueueMergeCandidate<'_>,
        plan: QueueValidationPlan<'_>,
    ) -> Result<DirectMergeReservation, MergeQueueError> {
        if !is_object_id(plan.base)
            || !is_object_id(plan.candidate)
            || plan.base.len() != plan.candidate.len()
            || plan.base == plan.candidate
            || plan.jobs.is_empty()
        {
            return Err(MergeQueueError::NotReady);
        }
        let (mut tx, _) = self.begin_reviewable_repository_change(repo, actor).await?;
        reserve_work(
            &mut tx,
            repo,
            actor,
            entry,
            &review,
            QueuePolicy {
                setting: plan.setting,
                source: plan.source,
                secret_mode: plan.secret_mode,
                storage: plan.storage,
            },
        )
        .await?;

        let mut jobs = Vec::new();
        if entry.pipeline_id.is_some() {
            // A retry of the exact installed candidate must not create a
            // second pipeline. Any change invalidates the previous run.
            if entry.base_sha == plan.base
                && entry.candidate_sha == plan.candidate
                && entry.workflow == plan.setting.workflow
            {
                locked_pipeline(&mut tx, entry).await?;
                return Ok(tx.into());
            }
            jobs = cancel_work_pipeline(&mut tx, entry).await?;
        }
        ensure_dispatch_workspace(&mut tx, repo.id).await?;
        let at = now();
        let reference = format!("refs/heads/{}", entry.target_branch);
        let pipeline = queue_pipeline(
            &mut tx,
            QueuePipeline {
                repo_id: repo.id,
                commit: plan.candidate,
                reference: &reference,
                path: &plan.setting.workflow,
                trigger: "merge_queue",
                timestamp: &at,
                event_key: None,
                workflow_sha: plan.base,
            },
            plan.jobs,
        )
        .await?
        .context("merge queue pipeline could not be created")?;
        storage_query!(&mut tx, sqlx::query("UPDATE merge_queue_entries SET base_sha = $2,
            candidate_sha = $3, workflow = $4, status = 'checking', started_at = $5, pipeline_id = $6
            WHERE id = $1").bind(entry.id).bind(plan.base).bind(plan.candidate).bind(&plan.setting.workflow)
            .bind(at).bind(pipeline), execute)?;
        Ok(DirectMergeReservation(
            tx,
            (!jobs.is_empty()).then(|| (self.pending_reads.clone(), jobs)),
        ))
    }

    /// Recheck the same repository, reviews and exact successful CI result
    /// under locks that stay held through the Git publication transaction.
    /// None means the dependency advisory rescan is still pending.
    pub async fn reserve_merge_queue_publication(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        entry: &MergeQueueWork,
        review: QueueMergeCandidate<'_>,
        plan: QueuePublication<'_>,
    ) -> Result<Option<DirectMergeReservation>, MergeQueueError> {
        let (mut tx, _) = self.begin_reviewable_repository_change(repo, actor).await?;
        reserve_work(
            &mut tx,
            repo,
            actor,
            entry,
            &review,
            QueuePolicy {
                setting: plan.setting,
                source: plan.source,
                secret_mode: plan.secret_mode,
                storage: plan.storage,
            },
        )
        .await?;
        if entry.workflow != plan.setting.workflow
            || entry.status != "checking"
            || entry.candidate_sha == entry.base_sha
            || !is_object_id(&entry.base_sha)
            || !is_object_id(&entry.candidate_sha)
        {
            return Err(MergeQueueError::QueueChanged);
        }
        let scan = check_locked_validation(
            &mut tx,
            QueueScanInput {
                entry,
                dependency_job: &plan.setting.dependency_scan_job,
                sast_job: &plan.setting.sast_scan_job,
                advisory_source: plan.advisory_source,
                now: Timestamp::now(),
                rescan_interval: plan.rescan_interval,
            },
        )
        .await?;
        match scan {
            QueueScanDecision::Ready => Ok(Some(tx.into())),
            QueueScanDecision::Waiting => Ok(None),
            QueueScanDecision::Blocked(reason) => Err(MergeQueueError::MergeBlocked(reason.into())),
        }
    }

    pub async fn finish_merge_queue_work(
        &self,
        expected: &MergeQueueWork,
        state: QueueTerminal,
        reason: &str,
    ) -> Result<bool> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin queue completion")?;
        // Match the repository -> queue entry -> pipeline lock order used by
        // candidate installation. Terminal rows are stable on repeated scans.
        let repo_lock = tx.locking_sql(
            "SELECT id FROM repos WHERE id = $1",
            "SELECT id FROM repos WHERE id = $1 FOR NO KEY UPDATE",
        );
        let repo_id: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(repo_lock).bind(expected.repo_id),
            fetch_optional
        )?;
        if repo_id.is_none() {
            return Ok(false);
        }
        let Some(current) = lock_work(&mut tx, expected.id).await? else {
            return Ok(false);
        };
        if !current.is_active() || &current != expected {
            return Ok(false);
        }
        let jobs = if matches!(state, QueueTerminal::Merged) {
            let matches: bool = storage_query!(
                &mut tx,
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pull_requests
                WHERE id = $1 AND repo_id = $2 AND state = 'merged' AND merge_commit = $3)"
                )
                .bind(current.pr_id)
                .bind(current.repo_id)
                .bind(&current.candidate_sha),
                fetch_one
            )?;
            if current.candidate_sha.is_empty() || !matches {
                return Ok(false);
            }
            Vec::new()
        } else {
            cancel_work_pipeline(&mut tx, &current).await?
        };
        let finished: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE merge_queue_entries
            SET status = $2, reason = $3, cleanup_pending = 1 WHERE id = $1
            AND status = $4 RETURNING id"
            )
            .bind(current.id)
            .bind(state.status())
            .bind(reason)
            .bind(current.status),
            fetch_optional
        )?;
        tx.commit().await.context("commit merge queue completion")?;
        self.pending_reads.notify_canceled(jobs);
        Ok(finished.is_some())
    }

    pub async fn clear_merge_queue_cleanup(&self, entry: &MergeQueueWork) -> Result<()> {
        self.require_write_access()?;
        on_pool!(self, |pool| sqlx::query(
            "UPDATE merge_queue_entries SET cleanup_pending = 0
            WHERE id = $1 AND repo_id = $2 AND status = $3 AND candidate_sha = $4
              AND status NOT IN ('queued','checking')"
        )
        .bind(entry.id)
        .bind(entry.repo_id)
        .bind(&entry.status)
        .bind(&entry.candidate_sha)
        .execute(pool)
        .await
        .map(|_| ()))
        .context("record merge candidate cleanup")
    }
}

async fn reserve_work(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    actor: &Identity,
    queued: &MergeQueueWork,
    review: &QueueMergeCandidate<'_>,
    policy: QueuePolicy<'_>,
) -> Result<(), MergeQueueError> {
    let setting = policy.setting;
    if queued.queued_by != Some(actor.id)
        || queued.repo_id != repo.id
        || queued.head_sha != review.head
        || queued.pr_id != review.request.id
        || queued.target_branch != review.request.target_branch
        || setting.workflow.is_empty()
        || setting.branch != queued.target_branch
        || setting.workflow != review.workflow
    {
        return Err(MergeQueueError::QueueChanged);
    }
    let snapshot = validate_merge_request(tx, repo.id, review).await?;
    lock_source(tx, repo.id, snapshot.request.source_repo_id, policy.source).await?;
    let current = lock_work(tx, queued.id)
        .await?
        .ok_or(MergeQueueError::QueueChanged)?;
    if !current.is_active() || &current != queued {
        return Err(MergeQueueError::QueueChanged);
    }
    let first: i64 = storage_query!(&mut *tx, sqlx::query_scalar("SELECT id FROM merge_queue_entries
        WHERE repo_id = $1 AND target_branch = $2 AND status IN ('queued','checking') ORDER BY id LIMIT 1")
        .bind(repo.id).bind(&current.target_branch), fetch_one)?;
    if current.id != first {
        return Err(MergeQueueError::QueueChanged);
    }
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!(
        "SELECT branch, workflow, dependency_scan_job, sast_scan_job FROM merge_queue_settings
        WHERE repo_id = $1 AND branch = $2{lock}"
    );
    let current_setting: Option<MergeQueueSetting> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo.id)
            .bind(&queued.target_branch),
        fetch_optional
    )?;
    if current_setting.as_ref() != Some(setting) {
        return Err(MergeQueueError::QueueChanged);
    }
    verify_merge_publication_policy(tx, &snapshot, policy.secret_mode, policy.storage).await?;
    verify_merge_review_gate(tx, &snapshot, review).await
}

async fn lock_work(tx: &mut UploadTransaction, id: i64) -> Result<Option<MergeQueueWork>> {
    let lock = tx.locking_sql("", " FOR UPDATE OF q");
    let sql = format!("{WORK_COLUMNS} WHERE q.id = $1{lock}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_optional
    )
    .context("lock merge queue entry")
}

async fn locked_pipeline(
    tx: &mut UploadTransaction,
    entry: &MergeQueueWork,
) -> Result<QueueValidationPipeline, MergeQueueError> {
    let id = entry.pipeline_id.ok_or_else(pipeline_mismatch)?;
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!("{PIPELINE}{lock}");
    let reference = format!("refs/heads/{}", entry.target_branch);
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(entry.repo_id)
            .bind(&entry.candidate_sha)
            .bind(&entry.base_sha)
            .bind(&entry.workflow)
            .bind(&reference),
        fetch_optional
    )?
    .ok_or_else(pipeline_mismatch)
}

fn pipeline_mismatch() -> MergeQueueError {
    MergeQueueError::MergeBlocked("validation pipeline does not match the merge candidate".into())
}

async fn cancel_work_pipeline(
    tx: &mut UploadTransaction,
    entry: &MergeQueueWork,
) -> Result<Vec<i64>> {
    let Some(id) = entry.pipeline_id else {
        return Ok(Vec::new());
    };
    let at = now();
    let canceled: Option<i64> = storage_query!(&mut *tx, sqlx::query_scalar("UPDATE pipelines
          SET status = 'canceled', finished_at = $3, dispatch_ready = 0, dispatch_token = '', dispatch_until = 0
          WHERE id = $1 AND repo_id = $2 AND trigger = 'merge_queue' AND commit_sha = $4
            AND workflow_sha = $5 AND workflow = $6 AND ref = $7
            AND status IN ('pending','running','awaiting_approval') RETURNING id")
        .bind(id).bind(entry.repo_id).bind(&at).bind(&entry.candidate_sha).bind(&entry.base_sha)
        .bind(&entry.workflow).bind(format!("refs/heads/{}", entry.target_branch)), fetch_optional)?;
    if canceled.is_some() {
        return Ok(tx.cancel_active_jobs(id, &at).await?);
    }
    Ok(Vec::new())
}

fn is_object_id(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64)
        && sha
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && sha.bytes().any(|byte| byte != b'0')
}

#[test]
fn validation_distinguishes_bad_clocks_from_a_missed_deadline() {
    use QueueScanDecision::*;
    let start = Timestamp::from_second(10).unwrap();
    let end = start + CHECK_TIMEOUT;
    let decide = |status: &str, finished_at: Option<String>, now| {
        QueueValidationPipeline {
            status: status.to_owned(),
            finished_at,
        }
        .decision(start, end, now)
    };
    let timeout = Blocked("merge result pipeline timed out");
    assert_eq!(decide("running", None, start), Waiting);
    assert_eq!(decide("running", None, end), timeout);
    assert_eq!(
        decide("success", None, end),
        Blocked("merge result pipeline has no completion time")
    );
    assert_eq!(
        decide("success", Some("invalid".into()), end),
        Blocked("merge result pipeline has invalid completion time")
    );
    let completed = |at: Timestamp| decide("success", Some(at.to_string()), end + CHECK_TIMEOUT);
    let tick = SignedDuration::from_nanos(1);
    assert_eq!(
        completed(start - tick),
        Blocked("merge result pipeline finished before validation started")
    );
    assert_eq!(completed(start), Ready);
    assert_eq!(completed(end), Ready);
    assert_eq!(completed(end + tick), timeout);
}
