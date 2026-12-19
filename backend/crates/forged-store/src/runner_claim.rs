use lru::LruCache;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use futures_util::TryStreamExt;
use jiff::Timestamp;
use sqlx::{AssertSqlSafe, SqlSafeStr, SqlStr};
use tokio::sync::Semaphore;

use crate::{
    Pool, RunnerAuditContext, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    runner_lease::{
        DISPATCHABLE_RUNNER_PIPELINE, RUNNER_JOB_LEASE, RUNNER_JOB_SCOPE, runner_job_token_hash,
    },
    runner_management::{RUNNER_AUDIT_INSERT, RUNNER_SCOPE_ACCESS},
};

pub const RUNNER_HEARTBEAT_GRACE: Duration = Duration::from_secs(90);
pub const RUNNER_TOKEN_PREFIX: &str = "forged_runner_";
const CI_ADMISSION_KEY: &str =
    "hashtextextended(current_database() || ':' || current_schema() || ':forged-ci-admission', 0)";
const CLAIM_ATTEMPTS: usize = 4;
pub(crate) const TRUSTED_HOST_PUSH: &str = "AND p.trigger='push' AND EXISTS (
                SELECT 1 FROM repos target_repo JOIN branch_protections bp ON bp.repo_id=target_repo.id
                WHERE target_repo.id=p.repo_id AND bp.pattern=target_repo.default_branch
                AND bp.require_pr=1 AND bp.block_force_push=1 AND bp.block_deletion=1 AND bp.required_approvals>0
                AND p.ref IN (target_repo.default_branch, 'refs/heads/' || target_repo.default_branch))";
static RUNNER_CREDENTIAL_CHECKS: Semaphore = Semaphore::const_new(8);

// Only memoize the deterministic digest. Every request still reads current runner state.
type RunnerDigests = LruCache<[u8; 32], String>;
static RUNNER_DIGESTS: LazyLock<Mutex<RunnerDigests>> =
    LazyLock::new(|| Mutex::new(RunnerDigests::new(NonZeroUsize::new(512).unwrap())));

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunnerExecutor {
    External,
    Docker,
    Shell,
}

impl RunnerExecutor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::External => "external",
            Self::Docker => "docker",
            Self::Shell => "shell",
        }
    }
}

#[derive(Default)]
pub struct RunnerScope {
    pub repo_id: Option<i64>,
    pub org_id: Option<i64>,
}

#[derive(sqlx::FromRow)]
pub struct Runner {
    pub id: i64,
    pub repo_id: Option<i64>,
    pub org_id: Option<i64>,
    pub name: String,
    #[sqlx(skip)]
    pub labels: Vec<String>,
    pub last_seen: Option<String>,
    pub disabled_reason: String,
    pub created_at: String,
    pub executor: String,
}

impl Runner {
    pub fn target_labels(labels: &[String]) -> Result<Option<String>> {
        let select = |options: &[&str]| {
            labels
                .iter()
                .filter(|s| options.contains(&s.as_str()))
                .map(String::as_str)
                .collect::<Vec<_>>()
        };
        ensure!(
            labels.iter().all(|label| !label.contains(',')),
            "runner labels must be separate values"
        );
        let modes = select(&["shell", "ssh", "cocoon"]);
        if modes.is_empty() {
            return Ok(None);
        }
        let systems = select(&["windows", "macos", "linux"]);
        let arches = select(&["arm64", "amd64"]);
        ensure!(
            modes.len() == 1
                && systems.len() == 1
                && arches.len() == 1
                && labels.iter().any(|s| s == "self-hosted"),
            "platform runner needs self-hosted, one executor, OS and architecture"
        );
        ensure!(
            !(modes[0] == "shell" && systems[0] == "windows"
                || modes[0] == "cocoon" && systems[0] == "macos" && arches[0] != "amd64"),
            "unsupported execution target"
        );
        Ok(Some(format!("{},{},{}", modes[0], systems[0], arches[0])))
    }

    pub fn execution_target(&self) -> Option<&str> {
        self.labels
            .iter()
            .map(String::as_str)
            .find(|s| matches!(*s, "shell" | "ssh" | "cocoon"))
    }

    pub fn accepts_target(&self, target: &str) -> bool {
        if self.execution_target().is_none() {
            return target.is_empty();
        }
        (self.repo_id.is_some() || self.execution_target() == Some("cocoon"))
            && Self::target_labels(&self.labels).is_ok_and(|s| s.as_deref() == Some(target))
    }

    fn last_seen_at(&self) -> Option<Timestamp> {
        self.last_seen.as_deref()?.parse().ok()
    }

    pub fn is_online(&self) -> bool {
        self.disabled_reason.is_empty()
            && self
                .last_seen_at()
                .is_some_and(|seen| seen + RUNNER_HEARTBEAT_GRACE > Timestamp::now())
    }

    pub fn poll_heartbeat_due(&self) -> bool {
        self.last_seen_at().is_none_or(|seen| {
            let elapsed = Timestamp::now() - seen;
            elapsed < jiff::SignedDuration::ZERO || elapsed >= jiff::SignedDuration::from_secs(15)
        })
    }
}

#[derive(sqlx::FromRow)]
struct RunnerRow {
    #[sqlx(flatten)]
    runner: Runner,
    labels_csv: String,
}

impl From<RunnerRow> for Runner {
    fn from(mut row: RunnerRow) -> Self {
        if !row.labels_csv.is_empty() {
            row.runner.labels = row.labels_csv.split(',').map(str::to_owned).collect();
        }
        row.runner.last_seen = row.runner.last_seen.filter(|seen| !seen.is_empty());
        row.runner
    }
}

// Keep the token out of Debug and out of database results. The HTTP layer
// returns the plaintext only in the successful claim response.
#[derive(sqlx::FromRow)]
pub struct ClaimedJob {
    pub job_id: i64,
    pub name: String,
    pub image: String,
    pub matrix_key: String,
    pub runner_service_level: i32,
    #[sqlx(skip)]
    pub labels: Vec<String>,
    pub repo_id: i64,
    pub repo_owner: String,
    pub repo_name: String,
    #[sqlx(rename = "ref")]
    pub reference: String,
    pub commit_sha: String,
    pub workflow: String,
    pub trigger: String,
    pub pipeline_id: i64,
    #[sqlx(skip)]
    pub job_token: String,
}

pub enum RunnerClaim {
    Job(Box<ClaimedJob>),
    Empty,
    Contended,
}

#[derive(sqlx::FromRow)]
struct ClaimCandidate {
    #[sqlx(flatten)]
    job: ClaimedJob,
    job_labels: String,
    workspace_id: String,
}

const RUNNER_COLUMNS: &str = "id, repo_id, org_id, name, labels AS labels_csv, last_seen,
    COALESCE(disabled_reason, '') AS disabled_reason, created_at, executor";
const REVOKE_LOCAL_RUNNER: &str = "UPDATE runners SET disabled_reason = 'revoked by administrator'";

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

macro_rules! audit_runner_mutation {
    ($tx:expr, $audit:expr, $action:literal, $id:expr, $name:expr, $scope:expr) => {
        sqlx::query(RUNNER_AUDIT_INSERT)
            .bind(now())
            .bind($audit.actor_id)
            .bind($audit.actor_name)
            .bind($action)
            .bind($id)
            .bind($name)
            .bind($audit.ip)
            .bind($audit.user_agent)
            .bind(serde_json::json!({ "org_id": $scope.org_id, "repo_id": $scope.repo_id }).to_string())
            .execute(&mut *$tx)
            .await
            .context("record Runner management audit")?;
    };
}

impl Store {
    pub async fn find_runner_by_token(&self, plain: &str) -> Result<Option<Runner>> {
        if !plain
            .strip_prefix(RUNNER_TOKEN_PREFIX)
            .is_some_and(|secret| {
                secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            return Ok(None);
        }
        let key: [u8; 32] = Sha256::digest(plain.as_bytes()).into();
        let cached = RUNNER_DIGESTS.lock().unwrap().get(&key).cloned();
        let missed = cached.is_none();
        let hash = match cached {
            Some(hash) => hash,
            None => runner_digest(plain).await?,
        };
        let sql = format!("SELECT {RUNNER_COLUMNS} FROM runners WHERE token_hash = $1 LIMIT 1");
        let row: Option<RunnerRow> =
            for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(&hash)
                .fetch_optional(pool)
                .await)
            .context("look up runner by token")?;
        if missed && row.is_some() {
            RUNNER_DIGESTS.lock().unwrap().put(key, hash);
        }
        Ok(row.map(Runner::from))
    }

    pub async fn heartbeat_runner(&self, id: i64) -> Result<bool> {
        self.require_write_access()?;
        let seen = now();
        let updated = for_pool!(self, |pool| sqlx::query(
            "UPDATE runners SET last_seen = $1 WHERE id = $2"
        )
        .bind(&seen)
        .bind(id)
        .execute(pool)
        .await
        .map(|result| result.rows_affected()))
        .context("record runner heartbeat")?;
        Ok(updated != 0)
    }

    pub async fn register_local_runner(
        &self,
        token: &str,
        name: &str,
        executor: RunnerExecutor,
    ) -> Result<()> {
        self.require_write_access()?;
        ensure!(
            executor != RunnerExecutor::External,
            "expected a local runner executor"
        );
        ensure!(
            token
                .strip_prefix(RUNNER_TOKEN_PREFIX)
                .is_some_and(|secret| {
                    secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
                }),
            "invalid local Docker runner token"
        );
        let hash = runner_digest(token).await?;
        let created = now();
        let sql = "INSERT INTO runners (name, token_hash, created_at, executor)
            VALUES ($1, $2, $3, $4) ON CONFLICT(token_hash) DO NOTHING";
        for_pool!(self, |pool| sqlx::query(sql)
            .bind(name)
            .bind(&hash)
            .bind(&created)
            .bind(executor.as_str())
            .execute(pool)
            .await
            .map(|_| ()))
        .context("register local runner")?;
        let existing: String = for_pool!(self, |pool| sqlx::query_scalar(
            "SELECT executor FROM runners WHERE token_hash = $1"
        )
        .bind(&hash)
        .fetch_one(pool)
        .await)
        .context("read local runner registration")?;
        ensure!(
            existing == executor.as_str(),
            "local runner identity is assigned to another executor"
        );
        Ok(())
    }

    /// The host updater holds this transaction until the serving process stops.
    pub async fn try_drain_ci(&self) -> Result<Option<impl Drop>> {
        self.require_write_access()?;
        let Pool::Postgres(pool) = &self.pool else {
            anyhow::bail!("CI host drain requires PostgreSQL");
        };
        let mut tx = pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await?;
        let locked: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT pg_try_advisory_xact_lock({CI_ADMISSION_KEY})"
        )))
        .fetch_one(&mut *tx)
        .await?;
        // A separate snapshot must include any claim committed just before the lock.
        if !locked
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM jobs WHERE status = 'running')",
            )
            .fetch_one(&mut *tx)
            .await?
        {
            return Ok(None);
        }
        Ok(Some(tx))
    }

    async fn matching_runner_labels(
        &self,
        runner_labels: &str,
        target: Option<&str>,
    ) -> Result<Option<String>> {
        let available = label_set(runner_labels);
        let mut matching = Vec::new();
        macro_rules! collect {
            ($pool:expr) => {{
                let mut labels = sqlx::query_scalar::<_, String>(
                    "WITH RECURSIVE queued(label) AS (
                         SELECT MIN(labels) FROM jobs WHERE status = 'queued-external'
                         UNION ALL
                         SELECT (SELECT MIN(labels) FROM jobs
                                 WHERE status = 'queued-external' AND labels > queued.label)
                         FROM queued WHERE label IS NOT NULL
                     ) SELECT label FROM queued WHERE label IS NOT NULL",
                )
                .fetch($pool);
                while let Some(csv) = labels
                    .try_next()
                    .await
                    .context("read queued runner labels")?
                {
                    let required = label_set(&csv);
                    if required.is_subset(&available)
                        && target.is_none_or(|mode| {
                            required.contains("self-hosted")
                                && required.contains(mode)
                                && ["linux", "windows", "macos"]
                                    .iter()
                                    .any(|os| required.contains(*os))
                                && ["amd64", "arm64"]
                                    .iter()
                                    .any(|arch| required.contains(*arch))
                        })
                    {
                        matching.push(csv);
                    }
                }
            }};
        }
        for_pool!(self, |pool| collect!(pool));
        if matching.is_empty() {
            return Ok(None);
        }
        Ok(Some(serde_json::to_string(&matching)?))
    }

    pub fn runner_claim_finished(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.runner_claimed.notified()
    }

    pub async fn claim_next_job_for_runner(
        &self,
        runner: &Runner,
        supports_pinned_workflow: bool,
        supports_sha256_source: bool,
        supported_service_level: i32,
    ) -> Result<RunnerClaim> {
        self.require_write_access()?;
        let runner_id = runner.id;
        let runner_labels = runner.labels.join(",");
        let (queue, label_filter, matching) = match runner.executor.as_str() {
            "external" => {
                let Some(matching) = self
                    .matching_runner_labels(&runner_labels, runner.execution_target())
                    .await?
                else {
                    return Ok(RunnerClaim::Empty);
                };
                let filter = match &self.pool {
                    Pool::Sqlite(_) => "j.labels IN (SELECT value FROM json_each($7))",
                    Pool::Postgres(_) => {
                        "j.labels IN (SELECT jsonb_array_elements_text(CAST($7 AS jsonb)))"
                    }
                };
                ("queued-external", filter, matching)
            }
            "docker" | "shell" => (
                if runner.executor == "docker" {
                    "queued-local"
                } else {
                    "queued-shell"
                },
                "(',' || j.labels || ',') NOT LIKE $7",
                "%,self-hosted,%".into(),
            ),
            _ => return Ok(RunnerClaim::Empty),
        };
        let (repository_scope, priority, capacity_filter, picked_filter) = if runner
            .repo_id
            .is_some()
        {
            (
                "AND r.id = $9 LIMIT 1",
                "j.id",
                "",
                "WHERE NOT EXISTS (SELECT 1 FROM workspace_usage active
                    WHERE active.workspace_id = picked.workspace_id AND active.running >= picked.runner_job_limit)",
            )
        } else {
            (
                "AND CAST($9 AS BIGINT) IS NULL",
                "e.last_runner_dispatch, j.id",
                "AND NOT EXISTS (SELECT 1 FROM workspace_usage active
                    WHERE active.workspace_id = w.workspace_id AND active.running >= w.runner_job_limit)",
                "",
            )
        };
        let trust = if matches!(runner.execution_target(), Some("shell" | "ssh")) {
            TRUSTED_HOST_PUSH
        } else {
            ""
        };
        let candidates_sql = format!(
            "WITH workspace_usage AS (
                SELECT rw.workspace_id, COUNT(*) AS running
                FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
                WHERE j.status = 'running' AND j.runner_id IS NOT NULL
                GROUP BY rw.workspace_id
            ), eligible AS (
                SELECT r.id, r.name AS repo_name, r.owner_id, r.org_id, rw.workspace_id,
                       w.last_runner_dispatch, w.runner_job_limit, rr.executor, rr.repo_id AS runner_repo
                FROM repos r JOIN repository_workspaces rw ON rw.repo_id = r.id
                JOIN ci_workspace_dispatch w ON w.workspace_id = rw.workspace_id
                JOIN runners rr ON rr.id = $1 AND {RUNNER_JOB_SCOPE}
                WHERE rr.executor = $5 AND rr.labels = $6 AND rw.workspace_id <> $8
                    {capacity_filter} {repository_scope}
            ), picked AS (
                SELECT j.id AS job_id, j.name, j.image, j.matrix_key, j.runner_service_level, j.labels AS job_labels,
                    j.pipeline_id, p.repo_id, p.ref, p.commit_sha, p.workflow, p.trigger,
                    e.repo_name, e.workspace_id, e.owner_id, e.org_id, e.runner_job_limit
                FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                JOIN eligible e ON e.id = p.repo_id
                WHERE j.status = '{queue}' AND {label_filter} {trust}
                AND (e.executor <> 'shell' OR p.trigger <> 'merge_queue')
                AND j.runner_service_level <= $4
                AND (j.runner_service_level < 3 OR (
                    p.trigger <> 'merge_queue' AND (e.executor = 'docker' OR e.runner_repo = e.id)
                ))
                AND {DISPATCHABLE_RUNNER_PIPELINE}
                AND (p.workflow_sha = '' OR $2)
                AND (length(p.commit_sha) = 40 OR ($3 AND length(p.commit_sha) = 64))
                ORDER BY {priority} LIMIT 1
            )
            SELECT picked.*, CAST(COALESCE(o.name, u.username) AS TEXT) AS repo_owner
            FROM picked JOIN users u ON u.id = picked.owner_id
            LEFT JOIN orgs o ON o.id = picked.org_id {picked_filter}"
        );
        let claim_sql = format!(
            "UPDATE jobs SET status = 'running', runner_id = $1, claimed_at = $2, started_at = $2,
                runner_token_hash = $3, runner_lease_until = $4
            WHERE id = $5 AND jobs.labels = $9 AND EXISTS (
                SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
                JOIN repository_workspaces rw ON rw.repo_id = r.id
                JOIN runners rr ON rr.id = $1 AND {RUNNER_JOB_SCOPE}
                WHERE p.id = jobs.pipeline_id {trust} AND rw.workspace_id = $6 AND {DISPATCHABLE_RUNNER_PIPELINE}
                    AND (p.workflow_sha = '' OR $8) AND rr.labels = $10
                    AND p.commit_sha = $12
                    AND (length(p.commit_sha) = 40 OR ($11 AND length(p.commit_sha) = 64))
                    AND jobs.status = '{queue}' AND rr.executor = $15
                    AND (rr.executor = 'external' OR (',' || jobs.labels || ',') NOT LIKE '%,self-hosted,%')
                    AND (rr.executor <> 'shell' OR p.trigger <> 'merge_queue')
                    AND jobs.runner_service_level <= $13
                    AND jobs.runner_service_level = $14
                    AND (jobs.runner_service_level < 3 OR (
                        p.trigger <> 'merge_queue' AND (rr.executor = 'docker' OR rr.repo_id = r.id)
                    ))
            ) AND (
                SELECT COUNT(*) FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
                WHERE rw.workspace_id = $6 AND j.status = 'running' AND j.runner_id IS NOT NULL
            ) < $7 RETURNING id"
        );

        let workspace = match &self.pool {
            Pool::Sqlite(_) => "$2".to_owned(),
            Pool::Postgres(_) => format!(
                "(SELECT workspace_id FROM ci_workspace_dispatch WHERE workspace_id = $2
                  AND pg_try_advisory_xact_lock_shared({CI_ADMISSION_KEY}) FOR UPDATE SKIP LOCKED)"
            ),
        };
        let reserve = format!(
            "UPDATE ci_workspace_dispatch SET last_runner_dispatch =
                 CASE WHEN last_runner_dispatch >= $1 THEN last_runner_dispatch + 1 ELSE $1 END
             WHERE workspace_id = {workspace} RETURNING CAST(runner_job_limit AS BIGINT) AS capacity"
        );
        let start = |id: &str| {
            format!(
                "UPDATE pipelines AS p SET status = 'running' WHERE p.id = {id} AND {DISPATCHABLE_RUNNER_PIPELINE} RETURNING id"
            )
        };
        let reserve_sql = match &self.pool {
            Pool::Sqlite(_) => reserve,
            Pool::Postgres(_) => format!(
                "WITH reserved AS ({reserve}), started AS ({})
                 SELECT capacity, EXISTS (SELECT 1 FROM started) FROM reserved",
                start("(SELECT CAST($3 AS BIGINT) FROM reserved)")
            ),
        };
        let mut busy_workspace = String::new();
        for _ in 0..CLAIM_ATTEMPTS {
            let candidate = for_pool!(self, |pool| sqlx::query_as::<_, ClaimCandidate>(
                AssertSqlSafe(candidates_sql.as_str())
            )
            .bind(runner_id)
            .bind(supports_pinned_workflow)
            .bind(supports_sha256_source)
            .bind(supported_service_level)
            .bind(&runner.executor)
            .bind(&runner_labels)
            .bind(&matching)
            .bind(&busy_workspace)
            .bind(runner.repo_id)
            .fetch_optional(pool)
            .await)
            .context("read runner claim candidate")?;
            let Some(ClaimCandidate {
                mut job,
                workspace_id,
                job_labels,
            }) = candidate
            else {
                if !busy_workspace.is_empty() {
                    busy_workspace.clear();
                    continue;
                }
                return Ok(RunnerClaim::Empty);
            };
            busy_workspace.clear();
            let mut tx = match &self.pool {
                Pool::Sqlite(pool) => {
                    UploadTransaction::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
                }
                Pool::Postgres(pool) => UploadTransaction::Postgres(
                    pool.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                        .await?,
                ),
            };
            let served_at = i64::try_from(Timestamp::now().as_nanosecond())
                .context("runner dispatch timestamp out of range")?;
            let reservation: Option<(i64, bool)> = match &mut tx {
                UploadTransaction::Postgres(tx) => {
                    sqlx::query_as(AssertSqlSafe(reserve_sql.as_str()))
                        .bind(served_at)
                        .bind(&workspace_id)
                        .bind(job.pipeline_id)
                        .fetch_optional(&mut **tx)
                        .await
                        .context("reserve workspace and start pipeline")?
                }
                UploadTransaction::Sqlite(tx) => {
                    let Some(limit) = sqlx::query_scalar(AssertSqlSafe(reserve_sql.as_str()))
                        .bind(served_at)
                        .bind(&workspace_id)
                        .fetch_optional(&mut **tx)
                        .await
                        .context("lock runner dispatch workspace")?
                    else {
                        continue;
                    };
                    let started: Option<i64> = sqlx::query_scalar(AssertSqlSafe(start("$1")))
                        .bind(job.pipeline_id)
                        .fetch_optional(&mut **tx)
                        .await
                        .context("mark claimed pipeline running")?;
                    Some((limit, started.is_some()))
                }
            };
            let Some((limit, started)) = reservation else {
                busy_workspace = workspace_id;
                continue;
            };
            if !started {
                continue;
            }

            let timing = forged_concurrency::CiTiming::capture();
            let claimed_at = Timestamp::now();
            let token = new_token("forged_job_")?;
            let updated: Option<i64> = storage_query!(
                &mut tx,
                sqlx::query_scalar(AssertSqlSafe(claim_sql.as_str()))
                    .bind(runner_id)
                    .bind(format!("{claimed_at:.9}"))
                    .bind(runner_job_token_hash(&token))
                    .bind((claimed_at + RUNNER_JOB_LEASE).as_millisecond())
                    .bind(job.job_id)
                    .bind(&workspace_id)
                    .bind(limit)
                    .bind(supports_pinned_workflow)
                    .bind(&job_labels)
                    .bind(&runner_labels)
                    .bind(supports_sha256_source)
                    .bind(&job.commit_sha)
                    .bind(supported_service_level)
                    .bind(job.runner_service_level)
                    .bind(&runner.executor),
                fetch_optional
            )
            .context("record runner job claim")?;
            if updated.is_none() {
                continue;
            }
            tx.commit().await.context("commit runner job claim")?;
            self.runner_claimed.notify_one();
            timing.record("claimed", job.job_id);
            job.job_token = token;
            job.labels = label_set(&job_labels).into_iter().collect();
            return Ok(RunnerClaim::Job(Box::new(job)));
        }
        Ok(RunnerClaim::Contended)
    }

    pub async fn create_runner(
        &self,
        scope: RunnerScope,
        name: &str,
        labels: &[String],
    ) -> Result<(Runner, String)> {
        self.create_runner_inner(scope, name, labels, None)
            .await?
            .context("runner creation did not return an ID")
    }

    pub async fn create_runner_audited(
        &self,
        scope: RunnerScope,
        name: &str,
        labels: &[String],
        audit: &RunnerAuditContext<'_>,
    ) -> Result<Option<(Runner, String)>> {
        self.create_runner_inner(scope, name, labels, Some(audit))
            .await
    }

    async fn create_runner_inner(
        &self,
        scope: RunnerScope,
        name: &str,
        labels: &[String],
        audit: Option<&RunnerAuditContext<'_>>,
    ) -> Result<Option<(Runner, String)>> {
        self.require_write_access()?;
        let name = name.trim();
        ensure!(!name.is_empty(), "runner name required");
        ensure!(
            scope
                .repo_id
                .is_none_or(|id| id > 0 && scope.org_id.is_none())
                && scope.org_id.is_none_or(|id| id > 0),
            "invalid runner scope"
        );
        let mut seen = BTreeSet::new();
        let labels: Vec<String> = labels
            .iter()
            .map(|label| normalize_runner_label(label))
            .filter(|label| !label.is_empty() && seen.insert(label.clone()))
            .collect();
        let labels_csv = labels.join(",");
        let plain = new_token(RUNNER_TOKEN_PREFIX)?;
        let hash = runner_digest(&plain).await?;
        let created_at = now();
        let sql = format!(
            "{RUNNER_SCOPE_ACCESS}
             INSERT INTO runners (repo_id, org_id, name, token_hash, labels, created_at)
             SELECT $1, $2, $4, $5, $6, $7 FROM scope_access
             WHERE CAST($3 AS BIGINT) IS NULL OR (scope_exists AND is_active AND can_admin)
             RETURNING id"
        );
        macro_rules! create {
            ($tx:expr) => {{
                let mut tx = $tx;
                let id: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(scope.repo_id)
                    .bind(scope.org_id)
                    .bind(audit.map(|audit| audit.actor_id))
                    .bind(name)
                    .bind(&hash)
                    .bind(&labels_csv)
                    .bind(&created_at)
                    .fetch_optional(&mut *tx)
                    .await
                    .context("create runner")?;
                let Some(id) = id else {
                    return Ok(None);
                };
                if let Some(audit) = audit {
                    audit_runner_mutation!(tx, audit, "runner.create", id, name, scope);
                }
                tx.commit().await.context("commit runner creation")?;
                id
            }};
        }
        let id = match &self.pool {
            Pool::Sqlite(pool) => create!(pool.begin_with("BEGIN IMMEDIATE").await?),
            Pool::Postgres(pool) => create!(pool.begin().await?),
        };
        Ok(Some((
            Runner {
                id,
                repo_id: scope.repo_id,
                org_id: scope.org_id,
                name: name.to_owned(),
                labels,
                last_seen: None,
                disabled_reason: String::new(),
                executor: RunnerExecutor::External.as_str().to_owned(),
                created_at,
            },
            plain,
        )))
    }

    pub async fn runner_by_id(&self, id: i64) -> Result<Option<Runner>> {
        let sql = format!("SELECT {RUNNER_COLUMNS} FROM runners WHERE id = $1");
        let row: Option<RunnerRow> =
            for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .fetch_optional(pool)
                .await)
            .context("load runner")?;
        Ok(row.map(Runner::from))
    }

    pub async fn list_runners(&self, repo_id: Option<i64>) -> Result<Vec<Runner>> {
        self.list_runners_inner(
            &RunnerScope {
                repo_id,
                org_id: None,
            },
            None,
        )
        .await
    }

    pub async fn list_org_runners(&self, org_id: i64) -> Result<Vec<Runner>> {
        self.list_runners_inner(
            &RunnerScope {
                repo_id: None,
                org_id: Some(org_id),
            },
            None,
        )
        .await
    }

    pub async fn list_runners_for_actor(
        &self,
        scope: &RunnerScope,
        actor_id: i64,
    ) -> Result<Vec<Runner>> {
        self.list_runners_inner(scope, Some(actor_id)).await
    }

    async fn list_runners_inner(
        &self,
        scope: &RunnerScope,
        actor_id: Option<i64>,
    ) -> Result<Vec<Runner>> {
        let sql = format!(
            "{RUNNER_SCOPE_ACCESS}
             SELECT {RUNNER_COLUMNS} FROM runners
             WHERE (CAST($3 AS BIGINT) IS NULL OR EXISTS (
                    SELECT 1 FROM scope_access
                    WHERE (CAST($1 AS BIGINT) IS NOT NULL AND can_read) OR ($1 IS NULL AND can_admin)
                ))
               AND (($2 IS NOT NULL AND repo_id IS NULL AND org_id = $2)
                OR ($2 IS NULL AND ($1 IS NULL
                    OR (repo_id IS NULL AND org_id IS NULL)
                    OR (repo_id = $1 AND org_id IS NULL)
                    OR (repo_id IS NULL AND org_id = (
                        SELECT org_id FROM repos WHERE id = $1 AND deleted_at = ''
                    ))
                )))
             ORDER BY (repo_id IS NULL) DESC, name"
        );
        let rows: Vec<RunnerRow> = for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(scope.repo_id)
            .bind(scope.org_id)
            .bind(actor_id)
            .fetch_all(pool)
            .await)
        .context("list runners")?;
        Ok(rows.into_iter().map(Runner::from).collect())
    }

    pub async fn delete_runner(&self, id: i64) -> Result<bool> {
        self.require_write_access()?;
        let disable = AssertSqlSafe(format!(
            "{REVOKE_LOCAL_RUNNER} WHERE id = $1 AND executor <> 'external'"
        ));
        for sql in [
            disable.into_sql_str(),
            SqlStr::from_static("DELETE FROM runners WHERE id = $1 AND executor = 'external'"),
        ] {
            let changed = for_pool!(self, |pool| sqlx::query(sql)
                .bind(id)
                .execute(pool)
                .await
                .map(|result| result.rows_affected()))
            .context("revoke runner")?;
            if changed != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub async fn delete_runner_audited(
        &self,
        id: i64,
        scope: &RunnerScope,
        audit: &RunnerAuditContext<'_>,
    ) -> Result<bool> {
        self.require_write_access()?;
        macro_rules! delete {
            ($tx:expr) => {{
                let mut tx = $tx;
                // Keep a disabled row for a managed token. Otherwise the next
                // service startup could register the same revoked credential.
                for (action, executor) in [
                    (REVOKE_LOCAL_RUNNER, "executor <> 'external'"),
                    ("DELETE FROM runners", "executor = 'external'"),
                ] {
                    let sql = format!("{RUNNER_SCOPE_ACCESS}
                         {action} WHERE id = $4 AND {executor}
                           AND (repo_id = $1 OR (repo_id IS NULL AND $1 IS NULL))
                           AND (org_id = $2 OR (org_id IS NULL AND $2 IS NULL))
                           AND EXISTS (SELECT 1 FROM scope_access WHERE scope_exists AND can_admin)
                         RETURNING name");
                    let name: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                        .bind(scope.repo_id)
                        .bind(scope.org_id)
                        .bind(audit.actor_id)
                        .bind(id)
                        .fetch_optional(&mut *tx)
                        .await
                        .context("revoke runner")?;
                    if let Some(name) = name {
                        audit_runner_mutation!(tx, audit, "runner.delete", id, &name, scope);
                        tx.commit().await.context("commit runner revocation")?;
                        return Ok(true);
                    }
                }
                Ok(false)
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => delete!(pool.begin_with("BEGIN IMMEDIATE").await?),
            Pool::Postgres(pool) => delete!(pool.begin().await?),
        }
    }

    pub async fn set_runner_disabled(&self, id: i64, reason: &str) -> Result<bool> {
        self.require_write_access()?;
        let updated = for_pool!(self, |pool| sqlx::query(
            "UPDATE runners SET disabled_reason = NULLIF($1, '') WHERE id = $2"
        )
        .bind(reason)
        .bind(id)
        .execute(pool)
        .await
        .map(|result| result.rows_affected()))
        .context("change runner availability")?;
        Ok(updated != 0)
    }

    pub async fn runner_queue_stats(&self) -> Result<(i64, i64)> {
        let threshold = format!("{:.9}", (Timestamp::now() - RUNNER_HEARTBEAT_GRACE));
        let sql = format!(
            "SELECT (SELECT COUNT(*) FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                JOIN repos r ON r.id = p.repo_id
                WHERE j.status IN ('queued-external', 'queued-local', 'queued-shell') AND r.deleted_at = '' AND {DISPATCHABLE_RUNNER_PIPELINE}),
                (SELECT COUNT(*) FROM runners WHERE last_seen > $1 AND COALESCE(disabled_reason, '') = '')"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(&threshold)
            .fetch_one(pool)
            .await)
        .context("count queued runner jobs and online runners")
    }
}

fn label_set(csv: &str) -> BTreeSet<String> {
    csv.split(',')
        .map(normalize_runner_label)
        .filter(|part| !part.is_empty())
        .collect()
}

pub fn normalize_runner_label(label: &str) -> String {
    // Lowercase each character to a single lowercase Unicode scalar value.
    label
        .trim()
        .chars()
        .flat_map(|character| character.to_lowercase().take(1))
        .collect()
}

fn new_token(prefix: &str) -> Result<String> {
    let mut entropy = [0_u8; 32];
    getrandom::fill(&mut entropy)
        .map_err(|error| anyhow!("generate runner token entropy: {error}"))?;
    Ok(format!("{prefix}{}", hex::encode(entropy)))
}

async fn runner_digest(plain: &str) -> Result<String> {
    let permit = RUNNER_CREDENTIAL_CHECKS
        .try_acquire()
        .context("runner authentication is busy")?;
    let plain = plain.to_owned();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_runner_token(&plain)
    })
    .await
    .context("calculate runner token digest")?
}

fn hash_runner_token(plain: &str) -> Result<String> {
    // Use fixed Argon2id parameters and domain salt for stable runner token hashes.
    let mut digest = [0_u8; 32];
    let params = Params::new(16 * 1024, 1, 2, Some(digest.len()))
        .map_err(|error| anyhow!("runner token hash parameters: {error}"))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(plain.as_bytes(), b"forged-runner-token-v1", &mut digest)
        .map_err(|error| anyhow!("hash runner token: {error}"))?;
    Ok(hex::encode(digest))
}

#[tokio::test]
async fn known_runner_rechecks_revocation_without_rehashing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(
        &crate::Database::Sqlite(dir.path().join("forge.db")),
        crate::Access::ReadWrite,
    )
    .await?;
    store.migrate().await?;
    let (runner, token) = store
        .create_runner(RunnerScope::default(), "build", &[])
        .await?;
    assert_eq!(
        store.find_runner_by_token(&token).await?.unwrap().id,
        runner.id
    );
    assert!(
        store
            .register_local_runner(&token, "other", RunnerExecutor::Docker)
            .await
            .is_err()
    );
    assert!(runner.poll_heartbeat_due());
    assert!(store.heartbeat_runner(runner.id).await?);
    let active = store.find_runner_by_token(&token).await?.unwrap();
    assert!(active.is_online());
    assert!(!active.poll_heartbeat_due());
    let _busy = RUNNER_CREDENTIAL_CHECKS.acquire_many(8).await?;
    assert_eq!(
        store.find_runner_by_token(&token).await?.unwrap().id,
        runner.id
    );
    store.delete_runner(runner.id).await?;
    assert!(store.find_runner_by_token(&token).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn sqlite_runner_claims() -> Result<()> {
    let dir = tempfile::tempdir()?;
    verify_runner_claims(crate::Database::Sqlite(dir.path().join("forge.db"))).await
}

#[cfg(test)]
pub(crate) async fn verify_runner_claims(database: crate::Database) -> Result<()> {
    use crate::{Access, RunnerJobGate, RunnerPipelinePlan, RunnerRouting};
    use tokio::time::timeout;
    let store = Store::open(&database, Access::ReadWrite).await?;
    store.migrate().await?;
    for_pool!(store, |pool| {
        sqlx::raw_sql(
        "INSERT INTO users(id, username, email, password_hash, created_at, updated_at) VALUES
            (1,'first','one@example.test','hash','t','t'), (2,'second','two@example.test','hash','t','t');
         INSERT INTO repos(id, owner_id, name, created_at, updated_at) VALUES
            (1,1,'one','t','t'), (2,2,'two','t','t');
         INSERT INTO ci_workspace_dispatch(workspace_id,runner_job_limit) VALUES
            ('personal:1',2), ('personal:2',1);
         INSERT INTO pipelines(id,repo_id,commit_sha,ref,created_at,dispatch_ready) VALUES
            (1,1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','main','t',0),
            (2,2,'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','main','t',1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 1024)
         INSERT INTO jobs(pipeline_id,name,status,labels)
             SELECT 1,'skip-' || i,'queued-external','gpu' FROM n;
         INSERT INTO jobs(pipeline_id,name,status,labels) VALUES
            (1,'a','queued-external','Linux, X64,linux'),
            (1,'b','queued-external','linux'), (1,'c','queued-external',''),
            (2,'d','pending','x64');"
    ).execute(pool).await.map(|_| ())
    })?;
    let (runner, _) = store
        .create_runner(
            RunnerScope::default(),
            "linux",
            &["linux".into(), "x64".into()],
        )
        .await?;
    let attempt = || store.claim_next_job_for_runner(&runner, true, true, 2);
    let claim = || async {
        Ok::<_, anyhow::Error>(match attempt().await? {
            RunnerClaim::Job(job) => Some(*job),
            RunnerClaim::Empty | RunnerClaim::Contended => None,
        })
    };
    let changed = store.runner_jobs_changed();
    let routing = RunnerRouting::External;
    let mut candidate = store
        .runner_dispatch_candidates(None, routing)
        .await?
        .pop()
        .unwrap();
    let plan = RunnerPipelinePlan {
        jobs: vec![crate::PendingPushJob {
            name: "d".into(),
            labels: "x64".into(),
            image: String::new(),
            needs: String::new(),
            matrix_key: String::new(),
            runner_service_level: 0,
        }],
        gates: [(
            "d".into(),
            RunnerJobGate {
                manual: false,
                environment: None,
            },
        )]
        .into(),
        routing,
    };
    assert!(store.advance_runner_pipeline(&mut candidate, &plan).await?);
    timeout(Duration::from_secs(1), changed).await?;
    let single = if matches!(database, crate::Database::Postgres(_)) {
        let peer = Store::open(&database, Access::ReadWrite).await?;
        let drain = peer.try_drain_ci().await?.unwrap();
        assert!(matches!(attempt().await?, RunnerClaim::Contended));
        drop(drain);
        let Pool::Postgres(pool) = &peer.pool else {
            unreachable!()
        };
        let mut lock = pool.begin().await?;
        sqlx::query("UPDATE ci_workspace_dispatch SET last_runner_dispatch = 1 WHERE workspace_id='personal:1'")
            .execute(&mut *lock).await?;
        let mut writer = store.begin_storage_transaction().await?;
        timeout(
            Duration::from_secs(2),
            crate::push_ci::ensure_dispatch_workspace(&mut writer, 1),
        )
        .await
        .context("pipeline creation waited for an existing workspace's dispatch counter")??;
        writer.commit().await?;
        let job = claim().await?.unwrap();
        assert!(matches!(attempt().await?, RunnerClaim::Contended));
        lock.rollback().await?;
        job
    } else {
        let first = claim().await?.unwrap();
        assert_eq!(first.name, "a");
        assert_eq!(first.labels, ["linux", "x64"]);
        claim().await?.unwrap()
    };
    assert_eq!(single.name, "d");
    let (a, b, c) = tokio::try_join!(claim(), claim(), claim())?;
    let mut claimed = [a, b, c].into_iter().flatten().collect::<Vec<_>>();
    claimed.sort_by_key(|job| job.job_id);
    let last = claimed.pop().unwrap();
    assert_eq!(last.name, "b");
    let running = || store.runner_job_context(runner.id, last.job_id, &last.job_token);
    assert!(!running().await?.unwrap().has_secrets);
    for_pool!(store, |pool| sqlx::query(
        "INSERT INTO ci_secrets (repo_id,name,encrypted,created_at,updated_at)
         VALUES (1,'BUILD_KEY','sealed','t','t')"
    )
    .execute(pool)
    .await
    .map(|_| ()))?;
    assert!(running().await?.unwrap().has_secrets);
    assert!(
        !store
            .runner_job_context(runner.id, single.job_id, &single.job_token)
            .await?
            .unwrap()
            .has_secrets
    );
    assert!(
        store
            .runner_job_context(runner.id, last.job_id, &single.job_token)
            .await?
            .is_none()
    );
    assert!(matches!(attempt().await?, RunnerClaim::Empty));
    let (dedicated, _) = store
        .create_runner(
            RunnerScope {
                repo_id: Some(1),
                org_id: None,
            },
            "dedicated",
            &["linux".into()],
        )
        .await?;
    assert!(matches!(
        store
            .claim_next_job_for_runner(&dedicated, true, true, 2)
            .await?,
        RunnerClaim::Empty
    ));
    let changed = store.runner_jobs_changed();
    store
        .complete_external_job(runner.id, last.job_id, &last.job_token, "success", 0)
        .await?;
    assert!(running().await?.is_none());
    timeout(Duration::from_secs(1), changed).await?;
    timeout(Duration::from_secs(1), store.wait_for_runner_dispatch()).await?;
    let state = async |id: i64| {
        for_pool!(store, |pool| sqlx::query_as::<_, (String, i64)>(
            "SELECT status, CAST(dispatch_ready AS BIGINT) FROM pipelines WHERE id = $1"
        )
        .bind(id)
        .fetch_one(pool)
        .await)
    };
    assert_eq!(state(1).await?, ("running".to_owned(), 1));
    let complete =
        || store.complete_external_job(runner.id, single.job_id, &single.job_token, "success", 0);
    assert!(matches!(
        complete().await?,
        crate::RunnerCompletion::Recorded { .. }
    ));
    assert_eq!(state(2).await?, ("success".to_owned(), 0));
    assert!(matches!(
        complete().await?,
        crate::RunnerCompletion::Replayed
    ));
    store.set_runner_disabled(runner.id, "paused").await?;
    assert!(matches!(attempt().await?, RunnerClaim::Empty));
    store.set_runner_disabled(runner.id, "").await?;
    for repo_id in [2, 1] {
        let (scoped, _) = store
            .create_runner(
                RunnerScope {
                    repo_id: Some(repo_id),
                    org_id: None,
                },
                &format!("scoped-{repo_id}"),
                &["linux".into()],
            )
            .await?;
        let candidate = store
            .claim_next_job_for_runner(&scoped, true, true, 2)
            .await?;
        if repo_id == 2 {
            assert!(matches!(candidate, RunnerClaim::Empty));
        } else {
            let RunnerClaim::Job(job) = candidate else {
                anyhow::bail!("missing scoped job");
            };
            assert_eq!(job.name, "c");
            assert_eq!(job.repo_id, repo_id);
            assert_eq!(job.repo_owner, "first");
        }
    }
    for_pool!(store, |pool| sqlx::raw_sql(
        "INSERT INTO pipelines(id,repo_id,commit_sha,ref,created_at,started_at) VALUES
            (3,2,'cccccccccccccccccccccccccccccccccccccccc','main','t','t'),
            (4,2,'dddddddddddddddddddddddddddddddddddddddd','main','t','t');
         INSERT INTO jobs(pipeline_id,name,status,labels) VALUES
            (3,'cancel','queued-external','x64'), (4,'expire','queued-external','x64');"
    )
    .execute(pool)
    .await
    .map(|_| ()))?;
    let canceled = claim().await?.unwrap();
    assert_eq!(canceled.name, "cancel");
    store
        .complete_external_job(
            runner.id,
            canceled.job_id,
            &canceled.job_token,
            "canceled",
            1,
        )
        .await?;
    assert_eq!(state(3).await?, ("failure".to_owned(), 0));
    assert_eq!(claim().await?.unwrap().name, "expire");
    store
        .expire_runner_leases(Timestamp::now() + Duration::from_secs(120))
        .await?;
    assert_eq!(state(4).await?, ("failure".to_owned(), 0));
    assert_eq!(state(2).await?, ("success".to_owned(), 0));
    for_pool!(store, |pool| sqlx::raw_sql(
        "INSERT INTO pipelines(id,repo_id,commit_sha,ref,created_at,dispatch_ready) VALUES
            (5,2,'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','main','t',1);
         INSERT INTO jobs(pipeline_id,name,status,labels) VALUES (5,'d','pending','unexpected');"
    )
    .execute(pool)
    .await
    .map(|_| ()))?;
    let mut changed_job = store
        .runner_dispatch_candidates(None, routing)
        .await?
        .into_iter()
        .find(|entry| entry.id == 5)
        .unwrap();
    assert!(
        store
            .advance_runner_pipeline(&mut changed_job, &plan)
            .await?
    );
    assert_eq!(state(5).await?, ("failure".to_owned(), 0));
    assert!(
        !store
            .advance_runner_pipeline(&mut changed_job, &plan)
            .await?
    );
    for_pool!(store, |pool| sqlx::raw_sql(
        "INSERT INTO pipelines(id,repo_id,commit_sha,ref,created_at,dispatch_ready) VALUES
            (6,2,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','main','t',1),
            (7,2,'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','main','t',1);
         INSERT INTO jobs(pipeline_id,name,status,labels) VALUES
            (6,'d','pending','x64'), (7,'d','pending','x64');"
    )
    .execute(pool)
    .await
    .map(|_| ()))?;
    let page = store.runner_dispatch_candidates(None, routing).await?;
    assert!(!crate::RunnerDispatchCandidate::single_workspace_page(
        &page
    ));
    let batch: Vec<_> = page
        .into_iter()
        .filter(|candidate| candidate.id >= 6)
        .collect();
    assert!(crate::RunnerDispatchCandidate::single_workspace_page(
        &batch
    ));
    let mut batch = batch.into_iter();
    let mut first = batch.next().unwrap();
    let mut next = batch.next().unwrap();
    assert!(store.advance_runner_pipeline(&mut first, &plan).await?);
    assert!(!store.advance_runner_pipeline(&mut next, &plan).await?);
    assert!(next.follow(&first));
    assert!(store.advance_runner_pipeline(&mut next, &plan).await?);
    assert!(!store.advance_runner_pipeline(&mut first, &plan).await?);
    for_pool!(store, |pool| {
        sqlx::raw_sql(
        "UPDATE ci_workspace_dispatch SET last_pipeline_dispatch = CASE WHEN workspace_id = 'personal:2' THEN 0 ELSE 1 END;
         WITH RECURSIVE n(i) AS (SELECT 8 UNION ALL SELECT i+1 FROM n WHERE i < 39)
         INSERT INTO pipelines(id,repo_id,commit_sha,ref,created_at,dispatch_ready)
             SELECT i,2,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','main','t',1 FROM n;
         INSERT INTO jobs(pipeline_id,name,status,labels)
             SELECT id,'d','pending','x64' FROM pipelines WHERE id BETWEEN 8 AND 39;"
    )
    .execute(pool)
    .await
    .map(|_| ())
    })?;
    let mut full = store.runner_dispatch_candidates(None, routing).await?;
    assert_eq!(full.len(), 32);
    assert!(full.iter().all(|c| c.repo_id == 2));
    assert!(crate::RunnerDispatchCandidate::single_workspace_page(&full));
    assert!(store.advance_runner_pipeline(&mut full[0], &plan).await?);
    let rotated = store.runner_dispatch_candidates(None, routing).await?;
    assert!(!rotated[0].same_workspace(&full[0]));
    let sql = format!("{} WHERE u.id = 2", crate::authentication::ACTIVE_IDENTITY);
    let owner: crate::Identity = for_pool!(store, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_one(pool)
        .await)?;
    let crate::RepoRead::Allowed(repo) = store
        .read_repository("second", "two", Some(owner.id))
        .await?
    else {
        anyhow::bail!("repository owner cannot read the pipeline");
    };
    let ids: Vec<i64> = for_pool!(store, |pool| sqlx::query_scalar(
        "SELECT id FROM jobs WHERE pipeline_id IN (38, 39) ORDER BY pipeline_id"
    )
    .fetch_all(pool)
    .await)?;
    let other = store.runner_job_canceled(ids[0]);
    let revoked = store.runner_job_canceled(ids[1]);
    let concurrent = store.runner_job_canceled(ids[1]);
    store
        .cancel_repository_pipeline(&repo, &owner, 39)
        .await
        .unwrap();
    timeout(Duration::from_secs(1), async {
        tokio::join!(revoked, concurrent)
    })
    .await?;
    let repeated = store.runner_job_canceled(ids[1]);
    store
        .cancel_repository_pipeline(&repo, &owner, 39)
        .await
        .unwrap();
    tokio::select! {
        biased;
        _ = other => anyhow::bail!("unrelated pipeline was signaled"),
        _ = repeated => anyhow::bail!("duplicate cancellation signaled a new waiter"),
        _ = std::future::ready(()) => {}
    }
    Ok(())
}
