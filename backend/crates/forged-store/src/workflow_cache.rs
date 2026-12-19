use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use crate::{
    Pool, Store,
    catalog::now,
    ci_cache_storage::{
        CacheStaging, CacheWorkspace, CiCacheEntry, CiCacheUpload, CiCacheUploadError,
        PendingCacheBlob, consume_cache_blob, lock_cache_workspace, reserve_cache_blob,
    },
    lfs_write::{UploadTransaction, storage_query},
    runner_lease::{RUNNER_JOB_SCOPE, runner_job_token_hash},
};

const DELETION_LEASE: SignedDuration = SignedDuration::from_mins(3);
pub const HOST_SHELL_CACHE_PREFIX: &str = "workflow-shell:";

pub struct WorkflowCacheScope {
    pub repo_id: i64,
    pub reference: String,
    pub fallback: String,
    pub archived: bool,
    pub host_shell: bool,
}

pub struct WorkflowCacheReservation {
    upload: CiCacheUpload,
    reference: String,
    job_id: i64,
    staging: CacheStaging,
}

#[derive(sqlx::FromRow)]
pub struct WorkflowCacheDeletion {
    pub location: String,
    pub repo_id: i64,
    lease_until: i64,
}

const CACHE_ENTRY: &str =
    "SELECT id, cache_key AS key, blob_path AS location, blob_size AS size, sha256
    FROM ci_cache WHERE repo_id = $1";

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

impl Store {
    pub async fn workflow_cache_scope(&self, job_id: i64) -> Result<Option<WorkflowCacheScope>> {
        let row: Option<(i64, String, String, String, bool, bool)> = for_pool!(self, |pool| {
            sqlx::query_as(
                "SELECT r.id, p.trigger, p.ref, r.default_branch, r.is_archived <> 0,
                    COALESCE(rr.executor = 'shell' OR (',' || rr.labels || ',') LIKE '%,shell,%' OR (',' || rr.labels || ',') LIKE '%,ssh,%', FALSE)
                 FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
                 JOIN repos r ON r.id = p.repo_id
                 LEFT JOIN runners rr ON rr.id = j.runner_id WHERE j.id = $1 AND r.deleted_at = ''",
            )
            .bind(job_id)
            .fetch_optional(pool)
            .await
        })?;
        Ok(row.map(
            |(repo_id, trigger, reference, default_branch, archived, host_shell)| {
                let reference = workflow_cache_ref(&trigger, &reference);
                let mut fallback = String::new();
                if !reference.is_empty() && !default_branch.is_empty() {
                    fallback = format!("refs/heads/{default_branch}");
                    if fallback == reference {
                        fallback.clear();
                    }
                }
                WorkflowCacheScope {
                    repo_id,
                    reference,
                    fallback,
                    archived,
                    host_shell,
                }
            },
        ))
    }

    pub async fn lookup_workflow_cache(
        &self,
        repo_id: i64,
        reference: &str,
        key: &str,
        version: &str,
        prefix: bool,
    ) -> Result<Option<CiCacheEntry>> {
        if reference.is_empty() {
            return Ok(None);
        }
        let key_predicate = if prefix {
            "substr(cache_key, 1, length(CAST($4 AS TEXT))) = $4"
        } else {
            "cache_key = $4"
        };
        let sql = format!(
            "{CACHE_ENTRY} AND ref_scope = $2 AND version_hash = $3 AND {key_predicate}
             ORDER BY created_at DESC, id DESC LIMIT 1"
        );
        let entry: Option<CiCacheEntry> =
            for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(reference)
                .bind(version)
                .bind(key)
                .fetch_optional(pool)
                .await)
            .context("look up workflow cache")?;
        if let Some(entry) = &entry {
            self.touch_ci_cache(entry.id).await;
        }
        Ok(entry)
    }

    pub async fn workflow_cache_entry(
        &self,
        scope: &WorkflowCacheScope,
        id: i64,
    ) -> Result<Option<CiCacheEntry>> {
        let sql = format!(
            "{CACHE_ENTRY} AND id = $2 AND ref_scope <> '' AND ref_scope IN ($3, $4)
            AND (version_hash LIKE $5) = $6"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(scope.repo_id)
            .bind(id)
            .bind(&scope.reference)
            .bind(&scope.fallback)
            .bind(format!("{HOST_SHELL_CACHE_PREFIX}%"))
            .bind(scope.host_shell)
            .fetch_optional(pool)
            .await)
        .context("load scoped workflow cache")
    }

    pub async fn touch_ci_cache(&self, id: i64) {
        if self.require_write_access().is_err() {
            return;
        }
        let timestamp = now();
        let _ = for_pool!(self, |pool| sqlx::query(
            "UPDATE ci_cache SET last_used_at = $1 WHERE id = $2 AND last_used_at < $1"
        )
        .bind(&timestamp)
        .bind(id)
        .execute(pool)
        .await
        .map(|_| ()));
    }

    pub async fn stage_workflow_cache(
        &self,
        upload: CiCacheUpload,
        blob: PendingCacheBlob,
        reference: String,
        job_id: i64,
        token: &str,
    ) -> Result<WorkflowCacheReservation, CiCacheUploadError> {
        use CiCacheUploadError::{Conflict, Forbidden, Unavailable};
        upload.validate()?;
        if reference.is_empty() {
            return Err(Forbidden);
        }
        let mut tx = self
            .begin_storage_transaction()
            .await
            .map_err(|error| Unavailable(error.into()))?;
        let (workspace, quota) =
            authorize_write(&mut tx, upload.repo_id, &reference, job_id, token).await?;
        let existing: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (
                SELECT 1 FROM ci_cache WHERE repo_id = $1 AND cache_key = $2 AND version_hash = $3
            )"
            )
            .bind(upload.repo_id)
            .bind(&upload.key)
            .bind(&upload.version),
            fetch_one
        )?;
        if existing {
            return Err(Conflict);
        }

        let staging =
            reserve_cache_blob(&mut tx, &upload, workspace, quota, upload.size, blob).await?;
        tx.commit().await?;
        Ok(WorkflowCacheReservation {
            upload,
            reference,
            job_id,
            staging,
        })
    }

    pub async fn publish_workflow_cache(
        &self,
        reservation: &WorkflowCacheReservation,
        token: &str,
    ) -> Result<CiCacheEntry, CiCacheUploadError> {
        use CiCacheUploadError::{Conflict, Unavailable};
        let upload = &reservation.upload;
        let mut tx = self
            .begin_storage_transaction()
            .await
            .map_err(|error| Unavailable(error.into()))?;
        let (workspace, quota) = authorize_write(
            &mut tx,
            upload.repo_id,
            &reservation.reference,
            reservation.job_id,
            token,
        )
        .await?;
        consume_cache_blob(&mut tx, upload, &reservation.staging, &workspace).await?;
        workspace.check_growth(&mut tx, quota, upload.size).await?;
        let timestamp = now();
        let entry: CiCacheEntry = storage_query!(
            &mut tx,
            sqlx::query_as("INSERT INTO ci_cache (repo_id, ref_scope, cache_key, version_hash, blob_path, blob_size, sha256, created_at, last_used_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
                ON CONFLICT (repo_id, cache_key, version_hash) DO NOTHING
                RETURNING id, cache_key AS key, blob_path AS location, blob_size AS size, sha256")
                .bind(upload.repo_id)
                .bind(&reservation.reference)
                .bind(&upload.key)
                .bind(&upload.version)
                .bind(&upload.location)
                .bind(upload.size)
                .bind(&upload.sha256)
                .bind(&timestamp),
            fetch_optional
        )?.ok_or(Conflict)?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO job_logs (job_id, seq, timestamp, stream, line)
                SELECT $1, COALESCE(MAX(seq) + 1, 0), $2, 'system', 'Workflow cache saved'
                FROM job_logs WHERE job_id = $1 ON CONFLICT (job_id, seq) DO NOTHING"
            )
            .bind(reservation.job_id)
            .bind(&timestamp),
            execute
        )?;
        tx.commit().await?;
        Ok(entry)
    }

    pub async fn cancel_workflow_cache(&self, reservation: &WorkflowCacheReservation) {
        self.cancel_cache_staging(&reservation.staging).await;
    }

    pub async fn prune_workflow_cache_entries(&self, cutoff: Timestamp) -> Result<u64> {
        self.require_write_access()?;
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let cutoff = format!("{cutoff:.9}");
        let sql = format!(
            "DELETE FROM ci_cache WHERE id IN (
                SELECT id FROM ci_cache WHERE last_used_at < $1
                ORDER BY last_used_at, id LIMIT 500{lock}
            ) AND last_used_at < $1"
        );
        for_pool!(self, |pool| sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&cutoff)
            .execute(pool)
            .await
            .map(|result| result.rows_affected()))
        .context("prune unused CI caches")
    }

    pub async fn claim_workflow_cache_deletions(
        &self,
        at: Timestamp,
    ) -> Result<Vec<WorkflowCacheDeletion>> {
        self.require_write_access()?;
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE ci_cache_blob_deletions SET retry_at = $2 WHERE blob_path IN (
                SELECT blob_path FROM ci_cache_blob_deletions WHERE retry_at <= $1
                ORDER BY retry_at, blob_path LIMIT 32{lock}
            ) AND retry_at <= $1
            RETURNING blob_path AS location, repo_id, retry_at AS lease_until"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(at.as_millisecond())
            .bind((at + DELETION_LEASE).as_millisecond())
            .fetch_all(pool)
            .await)
        .context("claim CI cache blob deletions")
    }

    pub async fn workflow_cache_blob_in_use(
        &self,
        deletion: &WorkflowCacheDeletion,
    ) -> Result<bool> {
        for_pool!(self, |pool| sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM ci_cache WHERE blob_path = $1)"
        )
        .bind(&deletion.location)
        .fetch_one(pool)
        .await)
        .context("check whether CI cache blob is in use")
    }

    pub async fn finish_workflow_cache_deletion(
        &self,
        deletion: &WorkflowCacheDeletion,
        retry_at: Option<Timestamp>,
    ) -> Result<()> {
        self.require_write_access()?;
        if let Some(retry_at) = retry_at {
            for_pool!(self, |pool| {
                sqlx::query(
                "UPDATE ci_cache_blob_deletions SET retry_at = $3 WHERE blob_path = $1 AND retry_at = $2"
            )
            .bind(&deletion.location)
            .bind(deletion.lease_until)
            .bind(retry_at.as_millisecond())
            .execute(pool)
            .await
            .map(|_| ())
            })?;
        } else {
            for_pool!(self, |pool| sqlx::query(
                "DELETE FROM ci_cache_blob_deletions WHERE blob_path = $1 AND retry_at = $2"
            )
            .bind(&deletion.location)
            .bind(deletion.lease_until)
            .execute(pool)
            .await
            .map(|_| ()))?;
        }
        Ok(())
    }
}

async fn authorize_write(
    tx: &mut UploadTransaction,
    repo_id: i64,
    expected_reference: &str,
    job_id: i64,
    token: &str,
) -> Result<(CacheWorkspace, i64), CiCacheUploadError> {
    use CiCacheUploadError::{Forbidden, InvalidLease, Maintenance};
    let maintenance: bool = storage_query!(
        &mut *tx,
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)"
        ),
        fetch_one
    )?;
    if maintenance {
        return Err(Maintenance);
    }
    let lock_repo = tx.locking_sql(
        "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' AND is_archived = 0",
        "SELECT id FROM repos WHERE id = $1 AND deleted_at = '' AND is_archived = 0 FOR UPDATE",
    );
    let repository: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(lock_repo).bind(repo_id),
        fetch_optional
    )?;
    if repository.is_none() {
        return Err(Forbidden);
    }
    let (workspace, quota) = lock_cache_workspace(tx, repo_id).await?;
    let lock_runner = tx.locking_sql("", " FOR SHARE OF rr");
    let sql = format!(
        "SELECT p.trigger, p.ref FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
         JOIN repos r ON r.id = p.repo_id JOIN runners rr ON rr.id = j.runner_id AND {RUNNER_JOB_SCOPE}
         WHERE j.id = $1 AND r.id = $2 AND j.status = 'success' AND j.runner_token_hash = $3
           AND j.runner_lease_until > $4{lock_runner}"
    );
    let attempt: Option<(String, String)> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(job_id)
            .bind(repo_id)
            .bind(runner_job_token_hash(token))
            .bind(Timestamp::now().as_millisecond()),
        fetch_optional
    )?;
    let (trigger, reference) = attempt.ok_or(InvalidLease)?;
    if workflow_cache_ref(&trigger, &reference) != expected_reference {
        return Err(Forbidden);
    }
    Ok((workspace, quota))
}

fn workflow_cache_ref(trigger: &str, reference: &str) -> String {
    if trigger == "schedule" && !reference.is_empty() {
        return format!("refs/heads/{reference}");
    }
    if matches!(trigger, "push" | "manual" | "workflow_dispatch") {
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        if !branch.is_empty() && (branch != reference || !reference.starts_with("refs/")) {
            return format!("refs/heads/{branch}");
        }
    }
    String::new()
}
