use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pipeline_read::{VISIBLE_JOB, VISIBLE_REPOSITORY},
};

#[derive(sqlx::FromRow)]
pub struct RepositoryExcerpt {
    pub path: String,
    pub content: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PipelineDiagnosis {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<i64>,
    pub body: String,
    pub model: String,
    pub created_at: String,
}

const FAILED_JOB_FOR_DIAGNOSIS: &str = "SELECT j.id FROM jobs j
    JOIN pipelines p ON p.id = j.pipeline_id JOIN repos r ON r.id = p.repo_id
    WHERE j.pipeline_id = $1 AND j.id = $2 AND j.finished_at = $3 AND j.status = 'failure'
        AND r.deleted_at = '' AND r.is_archived = 0
        AND NOT EXISTS (SELECT 1 FROM pipeline_diagnoses d WHERE d.pipeline_id = $1 AND d.job_id = $2)";

const LOG_TAIL: &str = "SELECT '[' || l.stream || '] ' ||
    substr(l.line, CASE WHEN length(l.line) > 4000 THEN length(l.line) - 3999 ELSE 1 END)
    FROM job_logs l JOIN visible_job j ON j.id = l.job_id ORDER BY l.seq DESC LIMIT 100";

macro_rules! read_pool {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

impl Store {
    pub async fn repository_ai_excerpts(
        &self,
        repo: i64,
        actor: i64,
        reference: &str,
        terms: &[String],
    ) -> Result<Vec<RepositoryExcerpt>> {
        let terms: Vec<_> = terms
            .iter()
            .filter(|term| {
                !term.is_empty() && term.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
            })
            .take(16)
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let (predicate, ranking, fragment, query) = match &self.pool {
            Pool::Sqlite(_) => (
                "file_index MATCH $4",
                "rank",
                "snippet(file_index, 3, '', '', ' … ', 64)",
                terms
                    .iter()
                    .map(|term| format!("\"{term}\"*"))
                    .collect::<Vec<_>>()
                    .join(" OR "),
            ),
            Pool::Postgres(_) => (
                "f.fts @@ to_tsquery('simple', $4)",
                "ts_rank(f.fts, to_tsquery('simple', $4)) DESC",
                "ts_headline('simple', f.content, to_tsquery('simple', $4), 'StartSel=\"\", StopSel=\"\", MaxWords=64, MinWords=12, MaxFragments=3')",
                terms
                    .iter()
                    .map(|term| format!("{term}:*"))
                    .collect::<Vec<_>>()
                    .join(" | "),
            ),
        };
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT f.path, substr({fragment}, 1, 4000) AS content
             FROM file_index f JOIN visible_repo r ON r.id = f.repo_id
             WHERE f.ref = $3 AND {predicate} ORDER BY {ranking}, f.path LIMIT 5"
        );
        read_pool!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor)
                .bind(reference)
                .bind(&query),
            fetch_all
        )
        .context("load repository excerpts")
    }

    pub async fn ai_diagnoses(
        &self,
        repo: i64,
        actor: i64,
        pipeline: i64,
    ) -> Result<Vec<PipelineDiagnosis>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY})
             SELECT d.id, d.job_id, d.body, d.model, d.created_at
             FROM pipeline_diagnoses d JOIN pipelines p ON p.id = d.pipeline_id
             JOIN visible_repo r ON r.id = p.repo_id
             WHERE p.id = $3 ORDER BY d.id"
        );
        read_pool!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor)
                .bind(pipeline),
            fetch_all
        )
        .context("list stored AI pipeline diagnoses")
    }

    pub async fn repository_ai_log_tail(
        &self,
        repo: i64,
        actor: i64,
        job: i64,
    ) -> Result<Vec<String>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY}), visible_job AS ({VISIBLE_JOB}) {LOG_TAIL}"
        );
        let mut rows: Vec<String> = read_pool!(
            self,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor)
                .bind(job),
            fetch_all
        )
        .context("load bounded AI diagnosis log tail")?;
        rows.reverse();
        Ok(rows)
    }

    pub async fn auto_diagnosis_logs(
        &self,
        pipeline: i64,
        job: i64,
        finished: &str,
    ) -> Result<Vec<String>> {
        let sql = format!("WITH visible_job AS ({FAILED_JOB_FOR_DIAGNOSIS}) {LOG_TAIL}");
        let mut rows: Vec<String> = read_pool!(
            self,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(pipeline)
                .bind(job)
                .bind(finished),
            fetch_all
        )
        .context("load failed job logs for automatic diagnosis")?;
        rows.reverse();
        Ok(rows)
    }

    pub async fn save_auto_diagnosis(
        &self,
        pipeline: i64,
        job: i64,
        finished: &str,
        body: &str,
        model: &str,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = format!(
            "INSERT INTO pipeline_diagnoses (pipeline_id, job_id, body, model, created_at)
            SELECT $1, failed.id, $4, $5, $6 FROM ({FAILED_JOB_FOR_DIAGNOSIS}) AS failed"
        );
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(pipeline)
                .bind(job)
                .bind(finished)
                .bind(body)
                .bind(model)
                .bind(now()),
            execute
        )?;
        tx.commit().await.context("save automatic CI diagnosis")
    }
}
