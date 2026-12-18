use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};

use crate::{
    Pool, RepositoryKey, Store,
    repository_read::VISIBLE_REQUESTED_REPOSITORY,
    runner_scheduler::{base_job, needed_jobs},
};

pub const JOB_LOG_BATCH_SIZE: usize = 256;

// Check the active actor and repository ACL in the same snapshot as the data
// query. The HTTP layer separately resolves the current credential and path.
pub(crate) const VISIBLE_REPOSITORY: &str = "SELECT r.id FROM repos r
    JOIN users actor ON actor.id = $2 AND actor.id > 0
        AND actor.deleted_at = '' AND actor.retired_at = ''
    WHERE r.id = $1 AND r.deleted_at = ''
        AND (r.is_private = 0 OR actor.is_admin <> 0
            OR (r.org_id IS NULL AND r.owner_id = actor.id)
            OR EXISTS (SELECT 1 FROM org_members m
                WHERE m.org_id = r.org_id AND m.user_id = actor.id AND m.role <> '')
            OR EXISTS (SELECT 1 FROM repo_collaborators c
                WHERE c.repo_id = r.id AND c.user_id = actor.id))";

const PIPELINE_COLUMNS: &str =
    "p.id, p.commit_sha, p.ref AS reference, p.workflow, p.workflow_sha, p.status, p.trigger,
     p.created_at, p.started_at, p.finished_at";

pub(crate) const VISIBLE_JOB: &str = "SELECT j.id, j.status FROM jobs j
    JOIN pipelines p ON p.id = j.pipeline_id
    JOIN visible_repo r ON r.id = p.repo_id
    WHERE j.id = $3";

#[derive(sqlx::FromRow)]
pub struct PipelineRun {
    pub id: i64,
    pub commit_sha: String,
    pub reference: String,
    pub workflow: String,
    pub workflow_sha: String,
    pub status: String,
    pub trigger: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(sqlx::FromRow)]
pub struct PipelineRunJob {
    #[sqlx(rename = "job_id")]
    pub id: i64,
    pub name: String,
    pub image: String,
    #[sqlx(rename = "job_status")]
    pub status: String,
    pub exit_code: i64,
    pub needs: String,
    pub matrix_key: String,
    pub labels: String,
    pub claimed_at: Option<String>,
    pub runner_id: Option<i64>,
    pub runner_name: Option<String>,
    pub runner_executor: Option<String>,
    #[sqlx(skip)]
    pub dependency_ids: Vec<i64>,
    #[sqlx(rename = "job_started_at")]
    pub started_at: Option<String>,
    #[sqlx(rename = "job_finished_at")]
    pub finished_at: Option<String>,
}

pub struct PipelineLogLine {
    pub seq: i64,
    pub timestamp: String,
    pub stream: String,
    pub line: String,
}

pub struct PipelineLogBatch {
    pub terminal: bool,
    pub lines: Vec<PipelineLogLine>,
}

#[derive(sqlx::FromRow)]
struct LogBatchRow {
    status: String,
    seq: Option<i64>,
    timestamp: String,
    stream: String,
    line: String,
}

macro_rules! read {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

impl Store {
    pub async fn commit_pipeline_state(
        &self,
        repo: i64,
        actor: i64,
        commit: &str,
    ) -> Result<Option<String>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT p.status FROM pipelines p JOIN visible_repo r ON r.id = p.repo_id
             WHERE p.commit_sha = $3 ORDER BY p.id DESC LIMIT 1"
        );
        read!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(repo)
            .bind(actor)
            .bind(commit)
            .fetch_optional(pool)
            .await)
        .context("load pipeline state for commit")
    }

    pub async fn repository_pipelines(
        &self,
        repo_id: i64,
        actor_id: i64,
        limit: i64,
    ) -> Result<Vec<PipelineRun>> {
        let limit = if (1..=200).contains(&limit) {
            limit
        } else {
            50
        };
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT {PIPELINE_COLUMNS} FROM pipelines p JOIN visible_repo r ON r.id = p.repo_id
             ORDER BY p.created_at DESC LIMIT $3"
        );
        read!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("load repository pipelines")
    }

    pub async fn repository_pipeline(
        &self,
        repo_id: i64,
        actor_id: i64,
        pipeline_id: i64,
    ) -> Result<Option<PipelineRun>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT {PIPELINE_COLUMNS} FROM pipelines p JOIN visible_repo r ON r.id = p.repo_id
             WHERE p.id = $3"
        );
        read!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id)
            .bind(pipeline_id)
            .fetch_optional(pool)
            .await)
        .context("load repository pipeline")
    }

    pub async fn repository_pipeline_detail(
        &self,
        key: RepositoryKey<'_>,
        actor_id: i64,
        pipeline_id: i64,
    ) -> Result<Option<(PipelineRun, Vec<PipelineRunJob>)>> {
        use futures_util::TryStreamExt;
        use sqlx::{FromRow, Row};
        if actor_id <= 0 {
            return Ok(None);
        }
        let predicate = self.repository_predicate(key);
        let sql = format!(
            "WITH requested AS (SELECT r.id FROM repos r WHERE r.deleted_at = '' AND {predicate} LIMIT 2),
             visible_repo AS ({VISIBLE_REQUESTED_REPOSITORY})
             SELECT {PIPELINE_COLUMNS}, j.id AS job_id, j.name, j.image, j.status AS job_status,
                    j.exit_code, j.needs, j.matrix_key, j.labels, j.started_at AS job_started_at,
                    j.finished_at AS job_finished_at, j.claimed_at, runner.id AS runner_id,
                    runner.name AS runner_name, runner.executor AS runner_executor
             FROM pipelines p JOIN visible_repo r ON r.id = p.repo_id
             LEFT JOIN jobs j ON j.pipeline_id = p.id
             LEFT JOIN runners runner ON runner.id = j.runner_id
             WHERE p.id = $4 ORDER BY j.id"
        );
        let mut pipeline = None;
        let mut jobs = Vec::new();
        read!(self, |pool| {
            let query = sqlx::query(sqlx::AssertSqlSafe(sql));
            let mut rows = match key {
                RepositoryKey::Path(namespace, name) => query.bind(namespace).bind(name),
                RepositoryKey::Known(repo) => query.bind(repo.id).bind(&repo.name),
            }
            .bind(actor_id)
            .bind(pipeline_id)
            .fetch(pool);
            while let Some(row) = rows.try_next().await.context("load pipeline detail")? {
                if pipeline.is_none() {
                    pipeline = Some(PipelineRun::from_row(&row)?);
                }
                if row.try_get::<Option<i64>, _>("job_id")?.is_some() {
                    jobs.push(PipelineRunJob::from_row(&row)?);
                }
            }
        });
        let mut groups = HashMap::<String, Vec<i64>>::new();
        for job in &jobs {
            groups
                .entry(base_job(&job.name).to_owned())
                .or_default()
                .push(job.id);
        }
        for job in &mut jobs {
            let mut seen = HashSet::new();
            for group in needed_jobs(&job.needs).filter(|name| seen.insert(*name)) {
                if let Some(ids) = groups.get(group) {
                    job.dependency_ids.extend_from_slice(ids);
                }
            }
        }
        Ok(pipeline.map(|run| (run, jobs)))
    }

    /// A visible job with no logs returns Some(None). The upper bound lets
    /// the REST response page through a finite sequence range.
    pub async fn repository_job_log_high_water(
        &self,
        repo_id: i64,
        actor_id: i64,
        job_id: i64,
    ) -> Result<Option<Option<i64>>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY}), visible_job AS ({VISIBLE_JOB})
             SELECT (SELECT MAX(seq) FROM job_logs l WHERE l.job_id = j.id)
             FROM visible_job j"
        );
        read!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id)
            .bind(job_id)
            .fetch_optional(pool)
            .await)
        .context("load repository job log boundary")
    }

    pub async fn repository_job_log_batch(
        &self,
        repo_id: i64,
        actor_id: i64,
        job_id: i64,
        from: i64,
        through: i64,
    ) -> Result<Option<PipelineLogBatch>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY}), visible_job AS ({VISIBLE_JOB}),
                  batch AS (
                      SELECT l.seq, l.timestamp, l.stream, l.line
                      FROM job_logs l JOIN visible_job j ON j.id = l.job_id
                      WHERE l.seq >= $4 AND l.seq <= $5
                      ORDER BY l.seq LIMIT {JOB_LOG_BATCH_SIZE}
                  )
             SELECT j.status, b.seq, COALESCE(b.timestamp, '') AS timestamp,
                    COALESCE(b.stream, '') AS stream, COALESCE(b.line, '') AS line
             FROM visible_job j LEFT JOIN batch b ON TRUE ORDER BY b.seq"
        );
        let rows: Vec<LogBatchRow> = read!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id)
            .bind(job_id)
            .bind(from)
            .bind(through)
            .fetch_all(pool)
            .await)
        .context("load bounded job log batch")?;
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        let terminal = matches!(first.status.as_str(), "success" | "failure" | "canceled");
        let lines = rows
            .into_iter()
            .filter_map(|row| {
                Some(PipelineLogLine {
                    seq: row.seq?,
                    timestamp: row.timestamp,
                    stream: row.stream,
                    line: row.line,
                })
            })
            .collect();
        Ok(Some(PipelineLogBatch { terminal, lines }))
    }
}
