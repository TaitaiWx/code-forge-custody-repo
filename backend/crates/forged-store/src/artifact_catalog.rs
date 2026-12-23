use crate::{
    Identity, PipelineControlError, Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    releases::for_pool,
};
use anyhow::{Result, ensure};
use serde::Serialize;

#[derive(Default)]
pub struct ArtifactFilter {
    pub before: i64,
    pub id: i64,
    pub branch: String,
    pub commit: String,
    pub platform: String,
    pub arch: String,
    pub name: String,
    pub successful: bool,
}

#[derive(Clone, Serialize, sqlx::FromRow)]
pub struct BuildArtifact {
    pub id: i64,
    pub name: String,
    pub size: i64,
    pub job_id: i64,
    pub pipeline_id: i64,
    pub job: String,
    pub labels: String,
    pub git_ref: String,
    pub commit_sha: String,
    pub workflow: String,
    pub status: String,
    pub created_at: String,
    pub sha256: String,
    pub signature_id: Option<i64>,
    pub verified_at: String,
    pub retained: bool,
}

pub struct VerifiedBuild {
    pub artifact: BuildArtifact,
    pub signature: i64,
}

#[derive(sqlx::FromRow)]
pub struct ReleaseRequest {
    pub repo_id: i64,
    pub tag: String,
    pub commit_sha: String,
    pub actor_id: i64,
    pub names: String,
}

const BUILD_FIELDS: &str = "a.id, a.name, a.size_bytes AS size, a.job_id, a.pipeline_id,
 j.name AS job, j.labels, p.ref AS git_ref, p.commit_sha, p.workflow, p.status, a.created_at,
 a.sha256, sig.id AS signature_id,
 CASE WHEN a.verified_signature_id = sig.id THEN a.verified_at ELSE '' END AS verified_at,
 (EXISTS(SELECT 1 FROM release_artifacts pin WHERE pin.artifact_id = a.id)
 OR EXISTS(SELECT 1 FROM deployments d WHERE d.artifact_id = a.id)) AS retained";
const BUILD_SOURCE: &str = "ci_artifacts a JOIN pipelines p ON p.id=a.pipeline_id
 JOIN jobs j ON j.id=a.job_id AND j.pipeline_id=p.id";

impl Store {
    pub async fn builds(&self, repo: i64, q: &ArtifactFilter) -> Result<Vec<BuildArtifact>> {
        let sql = format!("SELECT {BUILD_FIELDS} FROM {BUILD_SOURCE}
 LEFT JOIN ci_artifacts sig ON sig.id=(SELECT MAX(s.id) FROM ci_artifacts s
 WHERE s.job_id=a.job_id AND s.pipeline_id=p.id AND s.name=a.name || '.sig')
 WHERE p.repo_id=$1 AND a.id<$2 AND (CAST($3 AS BIGINT)=0 OR a.id=$3)
 AND ($4='' OR p.ref=$4 OR p.ref='refs/heads/' || $4)
 AND ($5='' OR p.commit_sha LIKE $5 || '%')
 AND ($6='' OR ',' || lower(j.labels) || ',' LIKE '%,' || $6 || ',%')
 AND ($7='' OR ',' || lower(j.labels) || ',' LIKE '%,' || $7 || ',%')
 AND ($8='' OR a.name=$8)
 AND (NOT $9 OR (j.status='success' AND p.status='success'))
 AND NOT (a.name LIKE '%.sig' AND EXISTS(SELECT 1 FROM ci_artifacts b WHERE b.job_id=a.job_id AND b.name || '.sig'=a.name))
 ORDER BY a.id DESC LIMIT 51");
        Ok(for_pool!(self, |pool| sqlx::query_as(
            sqlx::AssertSqlSafe(sql)
        )
        .bind(repo)
        .bind(if q.before > 0 { q.before } else { i64::MAX })
        .bind(q.id)
        .bind(&q.branch)
        .bind(&q.commit)
        .bind(&q.platform)
        .bind(&q.arch)
        .bind(&q.name)
        .bind(q.successful)
        .fetch_all(pool)
        .await)?)
    }

    pub async fn release_builds(
        &self,
        repo: i64,
        release: i64,
    ) -> Result<std::collections::HashMap<i64, Vec<BuildArtifact>>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            release_id: i64,
            #[sqlx(flatten)]
            artifact: BuildArtifact,
        }
        let sql = format!(
            "SELECT {BUILD_FIELDS},x.release_id FROM {BUILD_SOURCE}
 JOIN release_artifacts x ON x.artifact_id=a.id
 JOIN ci_artifacts sig ON sig.id=x.signature_id AND sig.job_id=a.job_id
 JOIN releases r ON r.id=x.release_id AND r.repo_id=p.repo_id
 WHERE p.repo_id=$1 AND (CAST($2 AS BIGINT)=0 OR x.release_id=$2) ORDER BY x.release_id,a.name"
        );
        let rows: Vec<Row> = for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo)
            .bind(release)
            .fetch_all(pool)
            .await)?;
        let mut groups = std::collections::HashMap::new();
        for row in rows {
            groups
                .entry(row.release_id)
                .or_insert_with(Vec::new)
                .push(row.artifact);
        }
        Ok(groups)
    }

    pub async fn record_artifact_check(
        &self,
        id: i64,
        digest: &str,
        signature: Option<i64>,
    ) -> Result<String> {
        let sql = "UPDATE ci_artifacts SET sha256=$2,verified_signature_id=$3,verified_at=$4 WHERE id=$1 AND (sha256='' OR sha256=$2) RETURNING verified_at";
        let at = if signature.is_some() {
            now()
        } else {
            String::new()
        };
        Ok(for_pool!(self, |pool| sqlx::query_scalar(sql)
            .bind(id)
            .bind(digest)
            .bind(signature)
            .bind(at)
            .fetch_one(pool)
            .await)?)
    }

    pub async fn invalidate_artifact_check(&self, id: i64, previous: &str) -> Result<()> {
        let sql = "UPDATE ci_artifacts SET verified_signature_id=NULL,verified_at='' WHERE id=$1 AND verified_at=$2";
        for_pool!(self, |pool| sqlx::query(sql)
            .bind(id)
            .bind(previous)
            .execute(pool)
            .await
            .map(|_| ()))?;
        Ok(())
    }

    pub async fn release_rule(&self, repo: i64) -> Result<String> {
        Ok(for_pool!(self, |pool| sqlx::query_scalar(
            "SELECT names FROM release_rules WHERE repo_id=$1"
        )
        .bind(repo)
        .fetch_optional(pool)
        .await)?
        .unwrap_or_default())
    }

    pub async fn set_release_rule(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        names: &str,
    ) -> Result<(), PipelineControlError> {
        let (mut tx, admin) = self.begin_pipeline_control(repo, actor).await?;
        if !admin {
            return Err(PipelineControlError::Forbidden);
        }
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM release_rules WHERE repo_id=$1").bind(repo.id),
            execute
        )?;
        if !names.is_empty() {
            storage_query!(
                &mut tx,
                sqlx::query("INSERT INTO release_rules(repo_id,names,enabled_at) VALUES($1,$2,$3)")
                    .bind(repo.id)
                    .bind(names)
                    .bind(now()),
                execute
            )?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn request_tag_release(
        &self,
        repo: i64,
        actor: i64,
        tag: &str,
        sha: &str,
        at: jiff::Timestamp,
    ) -> Result<()> {
        let sql = "INSERT INTO release_requests(repo_id,tag,commit_sha,actor_id,next_attempt,expires)
 SELECT repo_id,$2,$3,$4,$5,$6 FROM release_rules WHERE repo_id=$1 AND rtrim(enabled_at,'Z')<=rtrim($7,'Z')
 AND NOT EXISTS(SELECT 1 FROM releases WHERE repo_id=$1 AND tag=$2)
 ON CONFLICT(repo_id,tag) DO NOTHING";
        for_pool!(self, |pool| sqlx::query(sql)
            .bind(repo)
            .bind(tag)
            .bind(sha)
            .bind(actor)
            .bind(at.as_second())
            .bind(at.as_second() + 86400)
            .bind(format!("{at:.9}"))
            .execute(pool)
            .await
            .map(|_| ()))?;
        Ok(())
    }

    pub async fn due_tag_release(&self) -> Result<Option<ReleaseRequest>> {
        let at = jiff::Timestamp::now().as_second();
        let due: bool = for_pool!(self, |pool| sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM release_requests WHERE next_attempt<=$1)"
        )
        .bind(at)
        .fetch_one(pool)
        .await)?;
        if !due {
            return Ok(None);
        }
        let sql = "UPDATE release_requests SET next_attempt=$2 WHERE (repo_id,tag) IN
 (SELECT repo_id,tag FROM release_requests WHERE next_attempt<=$1 ORDER BY next_attempt LIMIT 1)
 AND next_attempt<=$1 RETURNING repo_id,tag,commit_sha,actor_id,
 (SELECT names FROM release_rules WHERE repo_id=release_requests.repo_id) AS names";
        let mut tx = self.begin_storage_transaction().await?;
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM release_requests WHERE expires<=$1").bind(at),
            execute
        )?;
        let req = storage_query!(
            &mut tx,
            sqlx::query_as(sql).bind(at).bind(at + 60),
            fetch_optional
        )?;
        tx.commit().await?;
        Ok(req)
    }

    pub async fn release_actor(&self, id: i64) -> Result<Option<Identity>> {
        Ok(for_pool!(self, |pool| {
            sqlx::query_as("SELECT id,CAST(username AS TEXT) AS username,CAST(email AS TEXT) AS email,
 (is_admin<>0) AS is_admin,email_verified_at FROM users WHERE id=$1 AND retired_at='' AND deleted_at=''").bind(id).fetch_optional(pool).await
        })?)
    }
}

impl VerifiedBuild {
    pub(crate) async fn lock(
        &self,
        tx: &mut UploadTransaction,
        repo: i64,
        sha: &str,
    ) -> Result<()> {
        let a = &self.artifact;
        let lock = tx.locking_sql("", " FOR UPDATE OF a,s");
        let sql = format!(
            "SELECT a.id FROM ci_artifacts a JOIN pipelines p ON p.id=a.pipeline_id
 JOIN jobs j ON j.id=a.job_id AND j.pipeline_id=p.id
 JOIN ci_artifacts s ON s.job_id=a.job_id AND s.pipeline_id=p.id AND s.name=a.name || '.sig'
 WHERE p.repo_id=$1 AND p.commit_sha=$2 AND p.status='success' AND j.status='success' AND a.id=$3
 AND s.id=$4 AND a.verified_signature_id=s.id AND a.sha256=$5 AND p.ref=$6 AND a.name=$7{lock}"
        );
        let found: Option<i64> = storage_query!(
            tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(sha)
                .bind(a.id)
                .bind(self.signature)
                .bind(&a.sha256)
                .bind(&a.git_ref)
                .bind(&a.name),
            fetch_optional
        )?;
        ensure!(found.is_some(), "artifact changed during verification");
        Ok(())
    }
}
