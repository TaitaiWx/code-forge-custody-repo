use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use jiff::Timestamp;

use crate::{
    PendingPushJob, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_ci::record_workflow_validation_job,
};

const DISPATCH_CANDIDATES: i64 = 32;
const MAX_JOBS: i64 = 1024;

#[derive(sqlx::FromRow)]
pub struct RunnerDispatchCandidate {
    pub id: i64,
    pub repo_id: i64,
    pub commit_sha: String,
    pub workflow: String,
    pub workflow_sha: String,
    pub trigger: String,
    pub redeploy_job: Option<String>,
    reference: String,
    workspace_id: String,
    last_pipeline_dispatch: i64,
}

impl RunnerDispatchCandidate {
    pub fn same_workspace(&self, other: &Self) -> bool {
        self.workspace_id == other.workspace_id
    }

    pub fn single_workspace_page(page: &[Self]) -> bool {
        !page.is_empty() && page.windows(2).all(|pair| pair[0].same_workspace(&pair[1]))
    }

    pub fn follow(&mut self, previous: &Self) -> bool {
        if !self.same_workspace(previous) || previous.id >= self.id {
            return false;
        }
        self.last_pipeline_dispatch = previous.last_pipeline_dispatch;
        true
    }
}

pub struct RunnerJobGate {
    pub manual: bool,
    pub environment: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunnerRouting {
    SelfHostedOnly,
    External,
    LocalDocker,
    LocalShell,
}

impl RunnerRouting {
    pub fn accepts_all_jobs(self) -> bool {
        self != Self::SelfHostedOnly
    }

    pub fn self_hosted(labels: &str) -> bool {
        labels.split(',').any(|label| label == "self-hosted")
    }
}

pub struct RunnerPipelinePlan {
    pub jobs: Vec<PendingPushJob>,
    pub gates: BTreeMap<String, RunnerJobGate>,
    pub routing: RunnerRouting,
}

#[derive(sqlx::FromRow)]
struct StoredJob {
    id: i64,
    name: String,
    image: String,
    needs: String,
    matrix_key: String,
    labels: String,
    runner_service_level: i32,
    status: String,
    manual_triggered: i64,
    runner_id: Option<i64>,
    runner_token_hash: String,
    runner_deployment_id: Option<i64>,
}

impl StoredJob {
    fn matches(&self, plan: &PendingPushJob) -> bool {
        self.name == plan.name
            && self.image == plan.image
            && self.needs == plan.needs
            && self.matrix_key == plan.matrix_key
            && self.labels == plan.labels
            && (self.runner_service_level == 0
                || self.runner_service_level == plan.runner_service_level)
    }
}

enum DeploymentGate {
    Pending(i64),
    Denied(&'static str),
    Ready(i64),
}

#[derive(Default)]
struct JobGroup {
    unfinished: usize,
    failed: bool,
}

macro_rules! settle_pipeline {
    ($tx:ident, $id:expr, $at:expr, $dispatch:expr) => {{
        let state: Option<String> = sqlx::query_scalar(
            "UPDATE pipelines SET status = outcome.state, started_at = COALESCE(started_at, $1),
                finished_at = CASE WHEN outcome.state IN ('success', 'failure') THEN $1 ELSE finished_at END,
                dispatch_ready = 0, dispatch_token = '', dispatch_until = 0
             FROM (SELECT CASE
                 WHEN COUNT(CASE WHEN status = 'running' THEN 1 END) > 0 THEN 'running'
                 WHEN COUNT(CASE WHEN status IN ('queued-external', 'queued-local', 'queued-shell') THEN 1 END) > 0 THEN 'pending'
                 WHEN COUNT(CASE WHEN status IN ('awaiting_approval', 'manual_pending') THEN 1 END) > 0 THEN 'awaiting_approval'
                 WHEN COUNT(CASE WHEN status = 'pending' THEN 1 END) > 0 THEN 'pending'
                 WHEN COUNT(*) = 0 OR COUNT(CASE WHEN status NOT IN ('success','failure','canceled') THEN 1 END) > 0 THEN NULL
                 WHEN COUNT(CASE WHEN status IN ('failure', 'canceled') THEN 1 END) > 0 THEN 'failure'
                 ELSE 'success' END AS state
                 FROM jobs WHERE pipeline_id = $2) outcome
             WHERE id = $2 AND outcome.state IS NOT NULL
               AND status IN ('pending','running','awaiting_approval')
               AND ($3 OR (started_at IS NOT NULL AND dispatch_until = 0 AND dispatch_token = ''
                           AND outcome.state IN ('success','failure'))) RETURNING status",
        )
        .bind($at)
        .bind($id)
        .bind($dispatch)
        .fetch_optional(&mut *$tx)
        .await?;
        if state.as_deref() == Some("failure") {
            sqlx::query(crate::ci_deployments::FAIL_ACTIVE_DEPLOYMENTS)
                .bind($id).bind($at).execute(&mut *$tx).await?;
        }
        if matches!(state.as_deref(), Some("success" | "failure")) {
            sqlx::query(crate::notifications::Event::Pipeline.sql())
                .bind($id).bind(0_i64).bind($at).execute(&mut *$tx).await?;
        }
        state.is_some()
    }};
}

pub(crate) use settle_pipeline;

impl Store {
    pub async fn wait_for_runner_dispatch(&self) {
        self.runner_dispatch.notified().await;
    }

    pub fn runner_jobs_changed(&self) -> impl Future<Output = ()> + '_ {
        self.runner_jobs.notified()
    }

    /// Reads candidates without consuming their wake or reserving workspace
    /// capacity while the scheduler verifies the workflow source.
    pub async fn runner_dispatch_candidates(
        &self,
        after: Option<&RunnerDispatchCandidate>,
        routing: RunnerRouting,
    ) -> Result<Vec<RunnerDispatchCandidate>> {
        let query = "
            SELECT p.id, p.repo_id, p.commit_sha, p.workflow, p.workflow_sha, p.trigger,
                   p.ref AS reference, w.workspace_id, w.last_pipeline_dispatch,
                   CASE WHEN p.trigger = 'redeploy' THEN
                       (SELECT name FROM jobs WHERE pipeline_id = p.id ORDER BY id LIMIT 1)
                   END AS redeploy_job
            FROM pipelines p JOIN repos r ON r.id = p.repo_id
            JOIN repository_workspaces rw ON rw.repo_id = r.id
            JOIN ci_workspace_dispatch w ON w.workspace_id = rw.workspace_id
            WHERE r.deleted_at = '' AND p.status IN ('pending', 'running', 'awaiting_approval')
              AND ((p.dispatch_until = 0 AND p.dispatch_ready = 1)
                OR (p.dispatch_until > 0 AND p.dispatch_until <= $1))
              AND (w.last_pipeline_dispatch, w.workspace_id, p.id) > ($2, $3, $4)
              AND ($5 = 1 OR NOT EXISTS (
                   SELECT 1 FROM jobs j WHERE j.pipeline_id = p.id
                     AND (',' || j.labels || ',') NOT LIKE '%,self-hosted,%'))
              AND (p.dispatch_until > 0 OR (SELECT COUNT(*) FROM pipelines active
                   JOIN repository_workspaces owner ON owner.repo_id = active.repo_id
                   WHERE owner.workspace_id = rw.workspace_id AND active.dispatch_until > 0
                     AND active.status IN ('pending', 'running', 'awaiting_approval')) < w.pipeline_limit)
            ORDER BY w.last_pipeline_dispatch, w.workspace_id, p.id LIMIT $6";
        let (served_at, workspace, id) = after.map_or((i64::MIN, "", 0), |candidate| {
            (
                candidate.last_pipeline_dispatch,
                candidate.workspace_id.as_str(),
                candidate.id,
            )
        });
        let now = Timestamp::now().as_millisecond();
        macro_rules! candidates {
            ($pool:expr) => {
                sqlx::query_as(query)
                    .bind(now)
                    .bind(served_at)
                    .bind(workspace)
                    .bind(id)
                    .bind(i32::from(routing.accepts_all_jobs()))
                    .bind(DISPATCH_CANDIDATES)
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => candidates!(pool),
            Pool::Postgres(pool) => candidates!(pool),
        }
        .context("read external Runner dispatch candidates")
    }

    /// Reject a persisted pipeline that has never dispatched. Started jobs
    /// continue to own their leases and completion must go through the executor.
    pub async fn fail_unplanned_runner_pipeline(
        &self,
        candidate: &RunnerDispatchCandidate,
        reason: &str,
    ) -> Result<bool> {
        self.require_write_access()?;
        Self::reject_plan(self.begin_storage_transaction().await?, candidate, reason).await
    }

    async fn reject_plan(
        mut tx: UploadTransaction,
        candidate: &RunnerDispatchCandidate,
        reason: &str,
    ) -> Result<bool> {
        let timestamp = now();
        let id: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE pipelines AS p SET status = 'failure', finished_at = $1,
                    dispatch_ready = 0, dispatch_token = '', dispatch_until = 0
                 WHERE p.id = $2 AND p.repo_id = $3 AND p.commit_sha = $4 AND p.ref = $5
                   AND p.workflow = $6 AND p.workflow_sha = $7 AND p.trigger = $8
                   AND p.status = 'pending' AND p.started_at IS NULL
                   AND ((p.dispatch_until = 0 AND p.dispatch_ready = 1)
                     OR (p.dispatch_until > 0 AND p.dispatch_until <= $9))
                   AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.pipeline_id = p.id AND j.status <> 'pending')
                   AND EXISTS (SELECT 1 FROM repos r JOIN repository_workspaces w ON w.repo_id = r.id
                               WHERE r.id = p.repo_id AND r.deleted_at = '' AND w.workspace_id = $10)
                 RETURNING id"
            )
            .bind(&timestamp)
            .bind(candidate.id)
            .bind(candidate.repo_id)
            .bind(&candidate.commit_sha)
            .bind(&candidate.reference)
            .bind(&candidate.workflow)
            .bind(&candidate.workflow_sha)
            .bind(&candidate.trigger)
            .bind(Timestamp::now().as_millisecond())
            .bind(&candidate.workspace_id),
            fetch_optional
        )
        .context("mark unplanned Runner pipeline as failed")?;
        let Some(id) = id else {
            return Ok(false);
        };
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE jobs SET status = 'canceled', finished_at = $1 WHERE pipeline_id = $2"
            )
            .bind(&timestamp)
            .bind(id),
            execute
        )
        .context("cancel unstarted jobs for failed Runner pipeline")?;
        crate::ci_deployments::fail_active_deployments(&mut tx, id, &timestamp).await?;
        record_workflow_validation_job(&mut tx, id, &timestamp, reason).await?;
        crate::notifications::Event::Pipeline
            .notify(&mut tx, id, 0, &timestamp)
            .await?;
        tx.commit()
            .await
            .context("commit Runner pipeline validation failure")?;
        Ok(true)
    }

    /// Applies one scheduler pass under workspace and pipeline locks. A
    /// rollback leaves the dispatch request available to another worker.
    pub async fn advance_runner_pipeline(
        &self,
        candidate: &mut RunnerDispatchCandidate,
        plan: &RunnerPipelinePlan,
    ) -> Result<bool> {
        self.require_write_access()?;

        macro_rules! schedule {
            ($driver:ident, $transaction:expr, $workspace_lock:literal, $pipeline_lock:literal, $environment_lock:literal) => {{
                let mut tx = $transaction;
                let limit: Option<i64> = sqlx::query_scalar(concat!(
                    "SELECT CAST(pipeline_limit AS BIGINT) FROM ci_workspace_dispatch
                     WHERE workspace_id = $1 AND last_pipeline_dispatch = $2",
                    $workspace_lock
                ))
                .bind(&candidate.workspace_id)
                .bind(candidate.last_pipeline_dispatch)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(limit) = limit else {
                    return Ok(false);
                };

                // Recheck capacity and lease ownership under the workspace
                // lock. On PostgreSQL that check needs a fresh snapshot.
                let previous: Option<String> = sqlx::query_scalar(concat!(
                    "SELECT p.status FROM pipelines p JOIN repos r ON r.id = p.repo_id
                     JOIN repository_workspaces rw ON rw.repo_id = r.id
                     WHERE p.id = $1 AND p.repo_id = $2 AND p.commit_sha = $3 AND p.ref = $4
                       AND p.workflow = $5 AND p.workflow_sha = $6 AND p.trigger = $7
                       AND r.deleted_at = '' AND rw.workspace_id = $8
                       AND p.status IN ('pending', 'running', 'awaiting_approval')
                       AND ((p.dispatch_until = 0 AND p.dispatch_ready = 1)
                         OR (p.dispatch_until > 0 AND p.dispatch_until <= $9))
                       AND (p.dispatch_until > 0 OR (SELECT COUNT(*) FROM pipelines active
                           JOIN repository_workspaces owner ON owner.repo_id = active.repo_id
                           WHERE owner.workspace_id = rw.workspace_id AND active.dispatch_until > 0
                             AND active.status IN ('pending', 'running', 'awaiting_approval')) < $10)",
                    $pipeline_lock
                ))
                .bind(candidate.id)
                .bind(candidate.repo_id)
                .bind(&candidate.commit_sha)
                .bind(&candidate.reference)
                .bind(&candidate.workflow)
                .bind(&candidate.workflow_sha)
                .bind(&candidate.trigger)
                .bind(&candidate.workspace_id)
                .bind(Timestamp::now().as_millisecond())
                .bind(limit)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(previous) = previous else {
                    return Ok(false);
                };
                let mut jobs: Vec<StoredJob> = sqlx::query_as(
                    "SELECT id, name, image, needs, matrix_key, labels, runner_service_level, status,
                            CAST(manual_triggered AS BIGINT) AS manual_triggered, runner_id, runner_token_hash, runner_deployment_id
                     FROM jobs WHERE pipeline_id = $1 ORDER BY id LIMIT $2",
                )
                .bind(candidate.id)
                .bind(MAX_JOBS + 1)
                .fetch_all(&mut *tx)
                .await?;
                if jobs.is_empty()
                    || jobs.len() != plan.jobs.len()
                    || !jobs.iter().zip(&plan.jobs).all(|(job, expected)| {
                        job.matches(expected) && plan.gates.contains_key(base_job(&job.name))
                    })
                {
                    let reason = if jobs.is_empty() {
                        "The persisted pipeline has no jobs."
                    } else {
                        "The persisted jobs do not match the recorded workflow commit."
                    };
                    return Self::reject_plan(UploadTransaction::$driver(tx), candidate, reason).await;
                }

                let timestamp = now();
                let timing = forged_concurrency::CiTiming::capture();
                let mut queued = Vec::new();
                macro_rules! transition {
                    ($job:expr, $state:expr, $code:expr, $deployment:expr, $level:expr, $log:expr) => {{
                        let job = $job;
                        let state: &str = $state;
                        let deployment: Option<i64> = $deployment;
                        let code: i64 = $code;
                        let level: i32 = $level;
                        let log: &str = $log;
                        if state != job.status {
                            if state.starts_with("queued-") {
                                queued.push(job.id);
                            }
                            let result = sqlx::query(
                                "UPDATE jobs SET status = $1,
                                    exit_code = CASE WHEN $1 IN ('failure', 'canceled') THEN $2 ELSE exit_code END,
                                    finished_at = CASE WHEN $1 IN ('failure', 'canceled') THEN $3 ELSE finished_at END,
                                    runner_deployment_id = CASE WHEN $1 IN ('queued-external', 'queued-local', 'queued-shell') THEN $4 ELSE runner_deployment_id END,
                                    runner_service_level = CASE
                                        WHEN $1 IN ('queued-external', 'queued-local') THEN $8
                                        WHEN $1 = 'queued-shell' THEN 0
                                        ELSE runner_service_level
                                    END
                                 WHERE id = $5 AND pipeline_id = $6 AND status = $7
                                   AND ($1 NOT IN ('queued-external', 'queued-local', 'queued-shell') OR CAST($4 AS BIGINT) IS NULL OR EXISTS (
                                       SELECT 1 FROM deployments d WHERE d.id = $4
                                         AND d.pipeline_id = jobs.pipeline_id AND d.state = 'in_progress'
                                   ))",
                            )
                            .bind(state)
                            .bind(code)
                            .bind(&timestamp)
                            .bind(deployment)
                            .bind(job.id)
                            .bind(candidate.id)
                            .bind(&job.status)
                            .bind(level)
                            .execute(&mut *tx)
                            .await?;
                            ensure!(result.rows_affected() == 1, "job status changed during external dispatch");
                            sqlx::query(
                                "INSERT INTO job_logs (job_id, seq, timestamp, stream, line)
                                 VALUES ($1, (SELECT COALESCE(MAX(seq) + 1, 0) FROM job_logs WHERE job_id = $1),
                                    $2, 'system', $3)",
                            )
                            .bind(job.id)
                            .bind(&timestamp)
                            .bind(log)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }};
                }

                for (job, expected) in jobs.iter_mut().zip(&plan.jobs) {
                    match job.status.as_str() {
                        "running"
                            if previous == "running"
                                && job.runner_id.is_none()
                                && job.runner_token_hash.is_empty() =>
                        {
                            transition!(&*job, "failure", 1, None, 0, "Interrupted local job. Check any external effects before retrying.");
                            job.status = "failure".into();
                        }
                        "running" if job.runner_id.is_none() && job.runner_token_hash.is_empty() => {
                            return Ok(false);
                        }
                        "manual_pending"
                            if !plan.gates[base_job(&job.name)].manual || job.manual_triggered != 0 =>
                        {
                            return Ok(false);
                        }
                        "queued-external" | "queued-local"
                            if job.runner_service_level == 0 && expected.runner_service_level > 0 =>
                        {
                            let upgraded = sqlx::query(
                                "UPDATE jobs SET runner_service_level = $1
                                 WHERE id = $2 AND pipeline_id = $3 AND status = $4
                                   AND runner_service_level = 0",
                            )
                            .bind(expected.runner_service_level)
                            .bind(job.id)
                            .bind(candidate.id)
                            .bind(&job.status)
                            .execute(&mut *tx)
                            .await?;
                            ensure!(upgraded.rows_affected() == 1, "queued job changed during external dispatch");
                            job.runner_service_level = expected.runner_service_level;
                        }
                        "running" | "queued-external" | "queued-local" | "queued-shell" | "manual_pending" | "awaiting_approval"
                        | "pending" | "success" | "failure" | "canceled" => {}
                        _ => return Ok(false),
                    }
                }

                let mut groups = HashMap::<&str, JobGroup>::new();
                let mut handled = Vec::with_capacity(jobs.len());
                for job in &jobs {
                    let group = groups.entry(base_job(&job.name)).or_default();
                    if terminal(&job.status) {
                        group.failed |= job.status != "success";
                    } else {
                        group.unfinished += 1;
                    }
                    handled.push(terminal(&job.status));
                }

                let reference = candidate.reference.as_str();
                let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
                let host_job=|labels:&str|labels.split(',').any(|s|matches!(s,"shell"|"ssh"));
                let trusted=if jobs.iter().any(|j|host_job(&j.labels)){
                    let query=format!("SELECT COUNT(*) FROM pipelines p WHERE p.id=$1 {}",crate::runner_claim::TRUSTED_HOST_PUSH);
                    sqlx::query_scalar::<_,i64>(sqlx::AssertSqlSafe(query)).bind(candidate.id).fetch_one(&mut *tx).await?==1
                }else{false};
                let mut environments = HashMap::new();
                let mut occupied = HashSet::new();
                let mut environment_jobs = HashMap::<&str, Vec<&StoredJob>>::new();
                for job in &jobs {
                    if let Some(name) = plan.gates[base_job(&job.name)].environment.as_deref() {
                        environment_jobs.entry(name).or_default().push(job);
                        if matches!(job.status.as_str(), "running" | "queued-external" | "queued-local" | "queued-shell") {
                            occupied.insert(name);
                        }
                    }
                }
                loop {
                    let mut finished = false;
                    for ((job, expected), handled) in jobs.iter().zip(&plan.jobs).zip(&mut handled) {
                        if *handled {
                            continue;
                        }
                        let mut blocked = false;
                        let mut ready = true;
                        for dep in needed_jobs(&job.needs) {
                            let Some(group) = groups.get(dep) else {
                                return Ok(false);
                            };
                            ready &= group.unfinished == 0;
                            blocked |= group.failed;
                        }
                        if !ready {
                            continue;
                        }
                        *handled = true;
                        let base = base_job(&job.name);
                        let gate = &plan.gates[base];
                        if blocked {
                            if matches!(job.status.as_str(), "running" | "queued-external" | "queued-local" | "queued-shell") {
                                return Ok(false);
                            }
                            let log = format!("==> Skipped: dep [{}] not satisfied", job.needs.replace(',', " "));
                            transition!(job, "canceled", 0, None, 0, &log);
                            finish_group(&mut groups, base);
                            finished = true;
                            continue;
                        }
                        if matches!(job.status.as_str(), "running" | "queued-external" | "queued-local" | "queued-shell" | "manual_pending") {
                            continue;
                        }
                        if !trusted && host_job(&job.labels) {
                            transition!(job,"failure",1,None,0,"Host execution requires a push to the protected default branch with mandatory PR approval, force-push and deletion protection");
                            finish_group(&mut groups,base);
                            finished=true;
                            continue;
                        }
                        if gate.manual && job.manual_triggered == 0 {
                            transition!(job, "manual_pending", 0, None, 0, "==> Job parked: waiting for manual trigger");
                            continue;
                        }

                        let mut deployment_id = None;
                        if let Some(name) = gate.environment.as_deref() {
                            if occupied.contains(name) {
                                continue;
                            }
                            let entry = environments.entry(name);
                            let deployment = match entry {
                                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                                std::collections::hash_map::Entry::Vacant(entry) => {
                                    let gate = 'environment: {
                                        // Hold the environment policy stable until the job transition
                                        // commits. Approval updates the deployment and wakes its
                                        // pipeline in one transaction.
                                        let environment: Option<(i64, i64, String)> = sqlx::query_as(concat!(
                                            "SELECT id, CAST(require_approval AS BIGINT), branch_pattern
                                             FROM environments WHERE repo_id = $1 AND name = $2",
                                            $environment_lock
                                        ))
                                        .bind(candidate.repo_id)
                                        .bind(name)
                                        .fetch_optional(&mut *tx)
                                        .await?;
                                        let Some((environment_id, require_approval, pattern)) = environment else {
                                            break 'environment DeploymentGate::Denied("is not configured");
                                        };
                                        if pattern.len().saturating_mul(reference.len()) > 64 * 1024
                                            || !crate::ci_deployments::environment_allows_branch(&pattern, reference)
                                            || !crate::ci_deployments::environment_allows_branch(&pattern, branch)
                                        {
                                            break 'environment DeploymentGate::Denied("does not allow this branch");
                                        }
                                        let busy: bool = sqlx::query_scalar(crate::ci_deployments::ACTIVE_DEPLOYMENT)
                                            .bind(environment_id)
                                            .bind(candidate.id)
                                            .bind(0_i64)
                                            .fetch_one(&mut *tx)
                                            .await?;
                                        if busy {
                                            break 'environment DeploymentGate::Denied("already has an active deployment");
                                        }
                                        let deployment: Option<(i64, String, Option<i64>)> = sqlx::query_as(
                                            "SELECT id, state, approved_by FROM deployments
                                             WHERE pipeline_id = $1 AND environment_id = $2 ORDER BY id LIMIT 1",
                                        )
                                        .bind(candidate.id)
                                        .bind(environment_id)
                                        .fetch_optional(&mut *tx)
                                        .await?;
                                        let (id, state, approved_by) = match deployment {
                                            Some(existing) => existing,
                                            None if candidate.trigger == "redeploy" => {
                                                break 'environment DeploymentGate::Denied("does not match the original deployment");
                                            }
                                            None => {
                                                let state = if require_approval == 0 { "in_progress" } else { "pending" };
                                                let description = format!("CI deployment of {:.8}", candidate.commit_sha);
                                                let id: i64 = sqlx::query_scalar(
                                                    "INSERT INTO deployments
                                                        (repo_id, environment_id, environment_name, commit_sha, branch, state,
                                                         pipeline_id, triggered_by_name, description, created_at, updated_at)
                                                     VALUES ($1, $2, $3, $4, $5, $6, $7, 'ci', $8, $9, $9) RETURNING id",
                                                )
                                                .bind(candidate.repo_id)
                                                .bind(environment_id)
                                                .bind(name)
                                                .bind(&candidate.commit_sha)
                                                .bind(branch)
                                                .bind(state)
                                                .bind(candidate.id)
                                                .bind(description)
                                                .bind(&timestamp)
                                                .fetch_one(&mut *tx)
                                                .await?;
                                                (id, state.to_owned(), None)
                                            }
                                        };
                                        match state.as_str() {
                                            "pending" => DeploymentGate::Pending(id),
                                            "rejected" => DeploymentGate::Denied("rejected"),
                                            "in_progress"
                                                if require_approval == 0 || approved_by.is_some_and(|id| id > 0) =>
                                            {
                                                DeploymentGate::Ready(id)
                                            }
                                            "in_progress" => DeploymentGate::Denied("requires recorded approval"),
                                            _ => DeploymentGate::Denied("has an incompatible deployment state"),
                                        }
                                    };
                                    entry.insert(gate)
                                }
                            };
                            match *deployment {
                                DeploymentGate::Pending(id) => {
                                    let log = format!("==> environment: {name} (deployment #{id}) waiting for approval");
                                    transition!(job, "awaiting_approval", 0, None, 0, &log);
                                    continue;
                                }
                                DeploymentGate::Denied(reason) => {
                                    let log = format!("==> environment: {name} {reason}");
                                    transition!(job, "failure", 1, None, 0, &log);
                                    finish_group(&mut groups, base);
                                    finished = true;
                                    continue;
                                }
                                DeploymentGate::Ready(id) => {
                                    occupied.insert(name);
                                    for next in &environment_jobs[name] {
                                        if next.runner_deployment_id.is_none() && next.id != job.id {
                                            sqlx::query("UPDATE jobs SET runner_deployment_id = $1 WHERE id = $2 AND pipeline_id = $3")
                                                .bind(id).bind(next.id).bind(candidate.id).execute(&mut *tx).await?;
                                        }
                                    }
                                    deployment_id = Some(id);
                                }
                            }
                        } else if job.status == "awaiting_approval" {
                            return Ok(false);
                        }

                        let self_hosted = RunnerRouting::self_hosted(&job.labels);
                        match plan.routing {
                            RunnerRouting::LocalDocker if !self_hosted => {
                                transition!(job, "queued-local", 0, deployment_id, expected.runner_service_level, "==> Queued for local Docker runner");
                            }
                            RunnerRouting::LocalShell if !self_hosted && candidate.trigger != "merge_queue" => {
                                transition!(job, "queued-shell", 0, deployment_id, 0, "==> Queued for host shell runner");
                            }
                            _ => {
                                let log = format!("==> Queued for external runner (labels: {})", job.labels.replace(',', ", "));
                                transition!(job, "queued-external", 0, deployment_id, expected.runner_service_level, &log);
                            }
                        }
                    }
                    if !finished {
                        break;
                    }
                }

                ensure!(
                    settle_pipeline!(tx, candidate.id, &timestamp, true),
                    "pipeline changed during dispatch"
                );

                let served_at = i64::try_from(Timestamp::now().as_nanosecond()).unwrap_or_default();
                let generation: i64 = sqlx::query_scalar(
                    "UPDATE ci_workspace_dispatch SET last_pipeline_dispatch =
                        CASE WHEN last_pipeline_dispatch >= $1 THEN last_pipeline_dispatch + 1 ELSE $1 END
                     WHERE workspace_id = $2 RETURNING last_pipeline_dispatch",
                )
                .bind(served_at)
                .bind(&candidate.workspace_id)
                .fetch_one(&mut *tx)
                .await?;
                tx.commit().await?;
                candidate.last_pipeline_dispatch = generation;
                if !queued.is_empty() {
                    for id in queued {
                        timing.record("dispatched", id);
                    }
                    self.runner_jobs.notify_waiters();
                }
                Ok(true)
            }};
        }

        match &self.pool {
            Pool::Sqlite(pool) => schedule!(
                Sqlite,
                pool.begin_with("BEGIN IMMEDIATE").await?,
                "",
                "",
                ""
            ),
            Pool::Postgres(pool) => schedule!(
                Postgres,
                pool.begin().await?,
                " FOR UPDATE SKIP LOCKED",
                " FOR NO KEY UPDATE OF p SKIP LOCKED",
                " FOR NO KEY UPDATE"
            ),
        }
    }
}

pub(crate) fn needed_jobs(needs: &str) -> impl Iterator<Item = &str> {
    needs
        .split(',')
        .map(str::trim)
        .filter(|dep| !dep.is_empty())
}

pub(crate) fn base_job(name: &str) -> &str {
    name.split_once(" (")
        .filter(|(base, _)| !base.is_empty())
        .map_or(name, |(base, _)| base)
}

fn terminal(state: &str) -> bool {
    matches!(state, "success" | "failure" | "canceled")
}

fn finish_group(groups: &mut HashMap<&str, JobGroup>, base: &str) {
    let group = groups.get_mut(base).expect("every job has a group");
    group.unfinished -= 1;
    group.failed = true;
}
