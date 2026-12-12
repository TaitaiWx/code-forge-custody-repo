use crate::{PipelineRun, Pool, RepoRead, Store, repository_read::VISIBLE_PIPELINE_REPOSITORY};
use anyhow::{Context, Result, ensure};

#[derive(Default)]
pub struct PipelineHistoryFilter {
    pub owner: String,
    pub repository: String,
    pub commit: String,
    pub status: String,
    pub before: Option<i64>,
}

#[derive(sqlx::FromRow)]
pub struct PipelineHistoryRow {
    #[sqlx(flatten)]
    pub run: PipelineRun,
    pub owner: String,
    pub repository: String,
    pub jobs_total: i64,
    pub jobs_finished: i64,
    pub focus_job_id: Option<i64>,
    pub focus_job_name: Option<String>,
}

impl Store {
    pub async fn pipeline_history(
        &self,
        actor: i64,
        filter: &PipelineHistoryFilter,
        limit: i64,
    ) -> Result<Vec<PipelineHistoryRow>> {
        ensure!(actor > 0, "an authenticated user is required");
        let repository_id = if !filter.owner.is_empty() && !filter.repository.is_empty() {
            match self
                .read_repository(&filter.owner, &filter.repository, Some(actor))
                .await?
            {
                RepoRead::Allowed(repository) => Some(repository.id),
                _ => return Ok(Vec::new()),
            }
        } else {
            None
        };
        macro_rules! query {
            ($pool:expr) => {{
                let mut query = sqlx::QueryBuilder::new("WITH page AS (
               SELECT p.id, p.commit_sha, p.ref AS reference, p.workflow, p.workflow_sha, p.status, p.trigger,
                      p.created_at, p.started_at, p.finished_at, r.name AS repository,
                      CAST(COALESCE(o.name, u.username) AS TEXT) AS owner
               FROM pipelines p JOIN repos r ON r.id = p.repo_id
               JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
               CROSS JOIN (SELECT CAST(");
                query.push_bind(actor).push(" AS BIGINT) AS id) history_viewer WHERE EXISTS (")
                    .push(VISIBLE_PIPELINE_REPOSITORY).push(")");
                if let Some(id) = repository_id {
                    query.push(" AND p.repo_id = ").push_bind(id);
                }
                if !filter.owner.is_empty() {
                    query.push(" AND LOWER(CAST(COALESCE(o.name, u.username) AS TEXT)) = LOWER(")
                        .push_bind(&filter.owner).push(")");
                }
                if !filter.repository.is_empty() {
                    query.push(" AND LOWER(r.name) = LOWER(").push_bind(&filter.repository).push(")");
                }
                if !filter.commit.is_empty() {
                    query.push(" AND p.commit_sha = ").push_bind(&filter.commit);
                }
                if filter.status == "active" {
                    query.push(" AND p.status IN ('pending', 'running', 'awaiting_approval')");
                } else if !filter.status.is_empty() {
                    query.push(" AND p.status = ").push_bind(&filter.status);
                }
                if let Some(before) = filter.before {
                    query.push(" AND p.id < ").push_bind(before);
                }
                query.push(" ORDER BY p.id DESC LIMIT ").push_bind(limit.clamp(1, 101));
                query.push("), nodes AS (
               SELECT j.pipeline_id, j.id, j.name,
                      COUNT(*) OVER (PARTITION BY j.pipeline_id) AS total,
                      SUM(CASE WHEN j.status IN ('success','failure','canceled','skipped') THEN 1 ELSE 0 END)
                          OVER (PARTITION BY j.pipeline_id) AS finished,
                      ROW_NUMBER() OVER (PARTITION BY j.pipeline_id ORDER BY
                          CASE WHEN j.status = 'failure' THEN 0
                               WHEN j.status IN ('manual_pending', 'awaiting_approval') THEN 1
                               WHEN j.status = 'running' THEN 2
                               WHEN j.status IN ('queued-external', 'queued-local', 'queued-shell') THEN 3
                               WHEN j.status = 'pending' THEN 4 ELSE 5 END, j.id) AS rank
               FROM jobs j WHERE j.pipeline_id IN (SELECT id FROM page)
             )
             SELECT page.*, COALESCE(nodes.total, 0) AS jobs_total, COALESCE(nodes.finished, 0) AS jobs_finished,
                    nodes.id AS focus_job_id, nodes.name AS focus_job_name
             FROM page LEFT JOIN nodes ON nodes.pipeline_id = page.id AND nodes.rank = 1
             ORDER BY page.id DESC");
                query.build_query_as::<PipelineHistoryRow>().fetch_all($pool).await
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => query!(pool),
            Pool::Postgres(pool) => query!(pool),
        }
        .context("read pipeline history")
    }
}
