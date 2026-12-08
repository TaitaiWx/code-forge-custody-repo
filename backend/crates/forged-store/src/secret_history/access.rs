use anyhow::Context;
use serde_json::json;

use crate::{
    AccountCredential, CiRequestContext, Identity, PipelineControlError, Pool, ReadableRepository,
    Store,
    account_credentials::{lock_account_credential, read_account_credential},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_protections::audit_repository_change,
};

use super::{
    HistoryAuditDetail, JOB_COLUMNS, PAGE_SIZE, SecretHistoryError, SecretHistoryFinding,
    SecretHistoryJob, SecretHistoryReport, history_findings,
};

impl Store {
    pub async fn read_secret_history(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        after: &str,
        generation: Option<i64>,
    ) -> Result<Option<SecretHistoryReport>, SecretHistoryError> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(
                pool.begin()
                    .await
                    .context("begin historical secret scan read")?,
            ),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await
                    .context("begin historical secret scan read")?,
            ),
        };
        let scope: Option<(String, String, bool)> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT CAST(COALESCE(o.name, repo_owner.username) AS TEXT), r.name,
                        (viewer.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = viewer.id)
                         OR COALESCE(m.role IN ('owner', 'admin'), FALSE)) AS can_admin
                 FROM repos r JOIN users repo_owner ON repo_owner.id = r.owner_id
                 LEFT JOIN orgs o ON o.id = r.org_id
                 JOIN users viewer ON viewer.id = $2 AND viewer.id > 0
                    AND viewer.deleted_at = '' AND viewer.retired_at = ''
                    AND CAST(viewer.username AS TEXT) = $3
                 LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = viewer.id
                 WHERE r.id = $1 AND r.deleted_at = ''"
            )
            .bind(repo.id)
            .bind(actor.id)
            .bind(&actor.username),
            fetch_optional
        )
        .context("check historical secret scan access")?;
        let (namespace, name, admin) = scope.ok_or(PipelineControlError::RepositoryNotFound)?;
        if namespace != repo.namespace || name != repo.name {
            return Err(PipelineControlError::RepositoryChanged.into());
        }
        if !admin {
            return Err(PipelineControlError::Forbidden.into());
        }
        if !read_account_credential(&mut tx, actor.id, credential).await? {
            return Err(SecretHistoryError::Unauthorized);
        }
        let report = history_report(&mut tx, repo.id, after, generation).await?;
        tx.commit()
            .await
            .context("commit historical secret scan read")?;
        Ok(report)
    }

    pub async fn queue_secret_history(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
    ) -> Result<SecretHistoryReport, SecretHistoryError> {
        let mut tx = self
            .begin_secret_history_change(repo, request.actor, credential)
            .await?;
        let requested = now();
        let queued: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO secret_history_scans (repo_id, actor_id, status, requested_at, updated_at)
                 VALUES ($1, $2, 'queued', $3, $3)
                 ON CONFLICT (repo_id) DO UPDATE SET generation = secret_history_scans.generation + 1,
                    actor_id = excluded.actor_id, status = 'queued', requested_at = excluded.requested_at,
                    updated_at = excluded.updated_at, total_objects = 0, checked_objects = 0,
                    skipped_objects = 0, finding_count = 0, snapshot_at = '', finished_at = '', reason = ''
                 WHERE secret_history_scans.status NOT IN ('queued', 'running')
                     AND secret_history_scans.cleanup_pending = 0
                 RETURNING generation"
            )
            .bind(repo.id)
            .bind(request.actor.id)
            .bind(&requested),
            fetch_optional
        )
        .context("queue historical secret scan")?;
        if let Some(generation) = queued {
            storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM secret_history_findings WHERE repo_id = $1").bind(repo.id),
                execute
            )
            .context("clear findings from previous historical secret scan")?;
            audit_repository_change(
                &mut tx,
                repo,
                request,
                "repo.secret_history.queue",
                json!({"generation": generation}),
            )
            .await?;
        }
        let report = history_report(&mut tx, repo.id, "", None)
            .await?
            .context("queued historical secret scan is missing")?;
        tx.commit()
            .await
            .context("commit historical secret scan queue")?;
        Ok(report)
    }

    /// Check live mutation authorization before starting an inline secret history scan.
    pub async fn authorize_inline_secret_history(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<(), SecretHistoryError> {
        let tx = self
            .begin_secret_history_change(repo, actor, credential)
            .await?;
        tx.commit()
            .await
            .context("commit historical secret scan authorization")?;
        Ok(())
    }

    pub async fn audit_inline_secret_history(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        complete: bool,
        reason: Option<&str>,
        findings: &[SecretHistoryFinding],
    ) -> Result<(), SecretHistoryError> {
        let mut tx = self
            .begin_secret_history_change(repo, request.actor, credential)
            .await?;
        let detail =
            serde_json::to_value(HistoryAuditDetail::new(complete, reason, findings, None))
                .context("serialize historical secret scan audit")?;
        audit_repository_change(&mut tx, repo, request, "repo.secret_scan", detail).await?;
        tx.commit()
            .await
            .context("commit historical secret scan audit")?;
        Ok(())
    }

    async fn begin_secret_history_change(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, SecretHistoryError> {
        let mut tx = self.begin_repository_admin_change(repo, actor).await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(SecretHistoryError::Unauthorized);
        }
        Ok(tx)
    }
}

async fn history_report(
    tx: &mut UploadTransaction,
    repo_id: i64,
    after: &str,
    generation: Option<i64>,
) -> Result<Option<SecretHistoryReport>, SecretHistoryError> {
    let sql = format!("SELECT {JOB_COLUMNS} FROM secret_history_scans WHERE repo_id = $1");
    let job: Option<SecretHistoryJob> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo_id),
        fetch_optional
    )
    .context("load historical secret scan")?;
    let Some(job) = job else {
        return Ok(None);
    };
    if generation.is_some_and(|generation| generation != job.generation) {
        return Err(SecretHistoryError::Changed);
    }
    if !after.is_empty() && job.active() {
        return Err(SecretHistoryError::InProgress);
    }
    let mut findings = history_findings(tx, &job, after, PAGE_SIZE + 1).await?;
    let next_after = if findings.len() > PAGE_SIZE {
        findings.truncate(PAGE_SIZE);
        findings.last().map(|finding| finding.object.clone())
    } else {
        None
    };
    Ok(Some(SecretHistoryReport {
        complete: job.status == "complete",
        job,
        findings,
        next_after,
    }))
}
