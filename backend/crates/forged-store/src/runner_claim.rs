use lru::LruCache;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::TryStreamExt;
use sqlx::{AssertSqlSafe, SqlSafeStr, SqlStr};
use tokio::sync::Semaphore;

use crate::{
    Pool, RunnerAuditContext, Store,
    catalog::now,
    runner_lease::{
        DISPATCHABLE_RUNNER_PIPELINE, RUNNER_JOB_LEASE, RUNNER_JOB_SCOPE, runner_job_token_hash,
    },
    runner_management::{RUNNER_AUDIT_INSERT, RUNNER_SCOPE_ACCESS},
};

pub const RUNNER_HEARTBEAT_GRACE: Duration = Duration::from_secs(90);
pub const RUNNER_TOKEN_PREFIX: &str = "forged_runner_";
const CI_ADMISSION_KEY: &str =
    "hashtextextended(current_database() || ':' || current_schema() || ':forged-ci-admission', 0)";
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
    fn last_seen_at(&self) -> Option<DateTime<Utc>> {
        self.last_seen.as_deref()?.parse().ok()
    }

    pub fn is_online(&self) -> bool {
        self.disabled_reason.is_empty()
            && self
                .last_seen_at()
                .is_some_and(|seen| seen + RUNNER_HEARTBEAT_GRACE > Utc::now())
    }

    pub fn poll_heartbeat_due(&self) -> bool {
        self.last_seen_at().is_none_or(|seen| {
            let elapsed = Utc::now() - seen;
            elapsed < chrono::Duration::zero() || elapsed >= chrono::Duration::seconds(15)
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

#[derive(sqlx::FromRow)]
struct ClaimCandidate {
    #[sqlx(flatten)]
    job: ClaimedJob,
    job_labels: String,
    runner_labels: String,
    workspace_id: String,
    managed: bool,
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

    pub async fn claim_next_job_for_runner(
        &self,
        runner_id: i64,
        supports_pinned_workflow: bool,
        supports_sha256_source: bool,
        supported_service_level: i32,
    ) -> Result<Option<ClaimedJob>> {
        self.require_write_access()?;
        let candidates_sql = format!(
            "WITH workspace_usage AS (
                SELECT rw.workspace_id, COUNT(*) AS running
                FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
                WHERE j.status = 'running' AND j.runner_id IS NOT NULL
                GROUP BY rw.workspace_id
            )
            SELECT j.id AS job_id, j.name, j.image, j.matrix_key, j.runner_service_level, j.labels AS job_labels,
                j.pipeline_id, p.repo_id, p.ref, p.commit_sha, p.workflow, p.trigger,
                CAST(COALESCE(o.name, u.username) AS TEXT) AS repo_owner, r.name AS repo_name,
                rr.labels AS runner_labels, rw.workspace_id, rr.executor <> 'external' AS managed
            FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
            JOIN repos r ON r.id = p.repo_id
            JOIN repository_workspaces rw ON rw.repo_id = r.id
            JOIN ci_workspace_dispatch w ON w.workspace_id = rw.workspace_id
            LEFT JOIN workspace_usage active ON active.workspace_id = w.workspace_id
            JOIN users u ON u.id = r.owner_id
            LEFT JOIN orgs o ON o.id = r.org_id
            JOIN runners rr ON rr.id = $1 AND {RUNNER_JOB_SCOPE}
            WHERE j.status = CASE rr.executor WHEN 'docker' THEN 'queued-local' WHEN 'shell' THEN 'queued-shell' ELSE 'queued-external' END
                AND (rr.executor = 'external' OR (',' || j.labels || ',') NOT LIKE '%,self-hosted,%')
                AND (rr.executor <> 'shell' OR p.trigger <> 'merge_queue')
                AND j.runner_service_level <= $4
                AND (j.runner_service_level < 3 OR (
                    p.trigger <> 'merge_queue' AND (rr.executor = 'docker' OR rr.repo_id = r.id)
                ))
                AND {DISPATCHABLE_RUNNER_PIPELINE}
                AND COALESCE(active.running, 0) < w.runner_job_limit
                AND (p.workflow_sha = '' OR $2)
                AND (length(p.commit_sha) = 40 OR ($3 AND length(p.commit_sha) = 64))
            ORDER BY w.last_runner_dispatch, j.id"
        );
        let claim_sql = format!(
            "UPDATE jobs SET status = 'running', runner_id = $1, claimed_at = $2, started_at = $2,
                runner_token_hash = $3, runner_lease_until = $4
            WHERE id = $5 AND jobs.labels = $9 AND EXISTS (
                SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
                JOIN repository_workspaces rw ON rw.repo_id = r.id
                JOIN runners rr ON rr.id = $1 AND {RUNNER_JOB_SCOPE}
                WHERE p.id = jobs.pipeline_id AND rw.workspace_id = $6 AND {DISPATCHABLE_RUNNER_PIPELINE}
                    AND (p.workflow_sha = '' OR $8) AND rr.labels = $10
                    AND p.commit_sha = $12
                    AND (length(p.commit_sha) = 40 OR ($11 AND length(p.commit_sha) = 64))
                    AND jobs.status = CASE rr.executor WHEN 'docker' THEN 'queued-local' WHEN 'shell' THEN 'queued-shell' ELSE 'queued-external' END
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
            ) < $7"
        );

        macro_rules! first_matching_job {
            ($pool:ident) => {{
                // A runner with specialized labels may skip many jobs. Read
                // candidates before acquiring SQLite's shared writer slot.
                let mut candidates =
                    sqlx::query_as::<_, ClaimCandidate>(sqlx::AssertSqlSafe(candidates_sql))
                        .bind(runner_id)
                        .bind(supports_pinned_workflow)
                        .bind(supports_sha256_source)
                        .bind(supported_service_level)
                        .fetch($pool);
                let mut picked = None;
                let mut runner_labels = None;
                while let Some(mut candidate) = candidates
                    .try_next()
                    .await
                    .context("read runner claim candidates")?
                {
                    let available =
                        runner_labels.get_or_insert_with(|| label_set(&candidate.runner_labels));
                    let needed = label_set(&candidate.job_labels);
                    if candidate.managed || needed.is_subset(available) {
                        candidate.job.labels = needed.into_iter().collect();
                        picked = Some(candidate);
                        break;
                    }
                }
                picked
            }};
        }
        let Some(ClaimCandidate {
            mut job,
            workspace_id,
            job_labels,
            runner_labels,
            ..
        }) = (match &self.pool {
            Pool::Sqlite(pool) => first_matching_job!(pool),
            Pool::Postgres(pool) => first_matching_job!(pool),
        })
        else {
            return Ok(None);
        };

        macro_rules! claim {
            ($transaction:expr, $lock_workspace:expr) => {{
                let mut tx = $transaction;

                // Holding the workspace row serializes the capacity recheck and
                // fairness update. On SQLite the immediate transaction gives the
                // same protection against concurrent writes.
                let limit: Option<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT CAST(runner_job_limit AS BIGINT) FROM ci_workspace_dispatch
                    WHERE workspace_id = $1{}", $lock_workspace
                )))
                .bind(&workspace_id)
                .fetch_optional(&mut *tx)
                .await
                .context("lock runner dispatch workspace")?;
                let Some(limit) = limit else {
                    return Ok(None);
                };

                // Acquire the pipeline before its job, as cancellation and completion do.
                // A lost job claim rolls this status change back with the transaction.
                let started = sqlx::query(
                    "UPDATE pipelines SET status = 'running' WHERE id = $1
                     AND status IN ('pending', 'running', 'awaiting_approval')",
                )
                .bind(job.pipeline_id)
                .execute(&mut *tx)
                .await
                .context("mark claimed pipeline running")?;
                if started.rows_affected() == 0 {
                    return Ok(None);
                }

                let claimed_at = Utc::now();
                let served_at = claimed_at
                    .timestamp_nanos_opt()
                    .context("runner dispatch timestamp out of range")?;
                let token = new_token("forged_job_")?;
                let updated = sqlx::query(sqlx::AssertSqlSafe(claim_sql))
                    .bind(runner_id)
                    .bind(claimed_at.to_rfc3339_opts(SecondsFormat::Nanos, true))
                    .bind(runner_job_token_hash(&token))
                    .bind((claimed_at + RUNNER_JOB_LEASE).timestamp_millis())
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
                    .execute(&mut *tx)
                    .await
                    .context("record runner job claim")?;
                if updated.rows_affected() == 0 {
                    return Ok(None);
                }
                sqlx::query(
                    "UPDATE ci_workspace_dispatch SET last_runner_dispatch =
                         CASE WHEN last_runner_dispatch >= $1 THEN last_runner_dispatch + 1 ELSE $1 END
                     WHERE workspace_id = $2",
                )
                .bind(served_at)
                .bind(&workspace_id)
                .execute(&mut *tx)
                .await
                .context("record runner workspace dispatch")?;
                tx.commit().await.context("commit runner job claim")?;
                job.job_token = token;
                Ok(Some(job))
            }};
        }

        match &self.pool {
            Pool::Sqlite(pool) => claim!(pool.begin_with("BEGIN IMMEDIATE").await?, ""),
            Pool::Postgres(pool) => claim!(
                pool.begin().await?,
                format_args!(
                    " AND pg_try_advisory_xact_lock_shared({CI_ADMISSION_KEY}) FOR UPDATE SKIP LOCKED"
                )
            ),
        }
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
        let threshold =
            (Utc::now() - RUNNER_HEARTBEAT_GRACE).to_rfc3339_opts(SecondsFormat::Nanos, true);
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
