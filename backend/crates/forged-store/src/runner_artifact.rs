use anyhow::{Context, Result, anyhow};
use jiff::{SignedDuration, Timestamp};

use crate::{
    ArtifactDownload, Pool, Store,
    catalog::now,
    lfs_write::{LfsUploadError, UploadTransaction, storage_query},
    object_migration::ci_artifact_keys,
    runner_lease::{DISPATCHABLE_RUNNER_PIPELINE, RUNNER_JOB_SCOPE, runner_job_token_hash},
};

pub const MAX_RUNNER_ARTIFACT_BYTES: u64 = 512 << 20;
const RESERVATION_TTL: SignedDuration = SignedDuration::from_mins(30);
const S3_SETTLE_TIME: SignedDuration = SignedDuration::from_mins(5);
const CLEANUP_LEASE: SignedDuration = SignedDuration::from_mins(2);
const ACTIVE_JOB: &str = "j.status = 'running' AND j.id = $1
    AND j.runner_token_hash = $2 AND j.runner_lease_until > $3";

pub fn valid_runner_artifact_name(name: &str) -> bool {
    name.len() <= 200
        && !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\', '\0', '\r', '\n'])
}

#[derive(Debug)]
pub enum RunnerArtifactError {
    LeaseLost,
    InvalidArtifact,
    Maintenance,
    QuotaExceeded,
    ReservationExpired,
    Database(anyhow::Error),
    CommitUncertain(sqlx::Error),
}

impl From<sqlx::Error> for RunnerArtifactError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

impl From<LfsUploadError> for RunnerArtifactError {
    fn from(error: LfsUploadError) -> Self {
        Self::Database(error.into())
    }
}

pub enum RunnerArtifactDownload {
    LeaseLost,
    Missing,
    Found(ArtifactDownload),
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
struct ArtifactJob {
    pipeline_id: i64,
    runner_id: i64,
    repo_id: i64,
    workspace_id: String,
    root_org_id: Option<i64>,
}

pub struct RunnerArtifactReservation {
    job: ArtifactJob,
    job_id: i64,
    reservation_id: String,
    name: String,
    size: i64,
    expires_at: i64,
    location: String,
}

impl RunnerArtifactReservation {
    pub fn key(&self) -> &str {
        self.location.strip_prefix("s3:").unwrap_or(&self.location)
    }

    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    pub fn remaining(&self) -> std::time::Duration {
        let ms = self
            .expires_at
            .saturating_sub(Timestamp::now().as_millisecond());
        std::time::Duration::from_millis(u64::try_from(ms).unwrap_or_default())
    }
}

#[derive(sqlx::FromRow)]
pub struct RunnerArtifactCleanup {
    upload_id: String,
    pipeline_id: i64,
    job_id: i64,
    storage_path: String,
    cleanup_lease_until: i64,
}

impl RunnerArtifactCleanup {
    /// Return the backend and key only when the record exactly matches the
    /// object that could have been written by the uploader.
    pub fn object(&self) -> Option<(bool, &str)> {
        let name = self.object_name()?;
        let (local, shared) = ci_artifact_keys(self.pipeline_id, self.job_id, name)?;
        match self.storage_path.strip_prefix("s3:") {
            Some(key) if key == shared => Some((true, key)),
            None if self.storage_path == local => Some((false, &self.storage_path)),
            _ => None,
        }
    }

    fn object_name(&self) -> Option<&str> {
        if self.upload_id.len() != 32
            || !self.upload_id.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        let name = self.storage_path.rsplit('/').next()?;
        (name.strip_prefix("artifact-")? == self.upload_id).then_some(name)
    }
}

impl Store {
    pub async fn runner_artifact_by_name(
        &self,
        job_id: i64,
        token: &str,
        name: &str,
    ) -> Result<RunnerArtifactDownload> {
        // The left join distinguishes an expired lease from a missing name
        // without exposing artifacts in a separate authorization snapshot.
        let sql = format!(
            "SELECT COALESCE(a.id, 0) AS id, p.id AS pipeline_id,
                    COALESCE(a.job_id, 0) AS job_id, COALESCE(a.name, '') AS name,
                    COALESCE(a.size_bytes, 0) AS size, COALESCE(a.storage_path, '') AS location,
                    TRUE AS can_read
             FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
             JOIN repos r ON r.id = p.repo_id
             JOIN runners rr ON rr.id = j.runner_id AND {RUNNER_JOB_SCOPE}
             LEFT JOIN ci_artifacts a ON a.id = (
                 SELECT artifact.id FROM ci_artifacts artifact
                 WHERE artifact.pipeline_id = p.id AND artifact.name = $4
                 ORDER BY artifact.id DESC LIMIT 1
             )
             WHERE {ACTIVE_JOB} AND {DISPATCHABLE_RUNNER_PIPELINE}"
        );
        let hash = runner_job_token_hash(token);
        let at = Timestamp::now().as_millisecond();
        macro_rules! load {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(job_id)
                    .bind(&hash)
                    .bind(at)
                    .bind(name)
                    .fetch_optional($pool)
                    .await
            };
        }
        let artifact: Option<ArtifactDownload> = match &self.pool {
            Pool::Sqlite(pool) => load!(pool),
            Pool::Postgres(pool) => load!(pool),
        }
        .context("load job artifact by name")?;
        Ok(match artifact {
            Some(artifact) if artifact.id != 0 => RunnerArtifactDownload::Found(artifact),
            Some(_) => RunnerArtifactDownload::Missing,
            None => RunnerArtifactDownload::LeaseLost,
        })
    }

    pub async fn reserve_runner_artifact(
        &self,
        job_id: i64,
        token: &str,
        name: &str,
        size: u64,
        remote: bool,
    ) -> Result<RunnerArtifactReservation, RunnerArtifactError> {
        if !valid_runner_artifact_name(name) || size > MAX_RUNNER_ARTIFACT_BYTES {
            return Err(RunnerArtifactError::InvalidArtifact);
        }
        let size = size as i64;
        let hash = runner_job_token_hash(token);
        let mut tx = self.begin_storage_transaction().await?;
        let job = tx.active_artifact_job(job_id, &hash).await?;
        let quota = tx.lock_artifact_storage(&job).await?;
        tx.check_artifact_lease(&job, job_id, &hash).await?;

        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| {
            RunnerArtifactError::Database(anyhow!("generate artifact upload ID: {error}"))
        })?;
        let reservation_id = hex::encode(random);
        let (local_key, remote_key) = ci_artifact_keys(
            job.pipeline_id,
            job_id,
            &format!("artifact-{reservation_id}"),
        )
        .ok_or(RunnerArtifactError::InvalidArtifact)?;
        let at = Timestamp::now();
        let expires_at = (at + RESERVATION_TTL).as_millisecond();
        let mut cleanup_after = expires_at;
        let location = if remote {
            cleanup_after = (at + RESERVATION_TTL + S3_SETTLE_TIME).as_millisecond();
            format!("s3:{remote_key}")
        } else {
            local_key
        };
        if let Some(org) = job.root_org_id {
            tx.check_artifact_quota(&job, org, quota, size).await?;
            storage_query!(
                &mut tx,
                sqlx::query(
                    "DELETE FROM storage_upload_reservations WHERE org_id = $1 AND expires_at <= $2"
                )
                .bind(org)
                .bind(at.as_millisecond()),
                execute
            )?;
            storage_query!(
                &mut tx,
                sqlx::query("INSERT INTO storage_upload_reservations (id, repo_id, org_id, size_bytes, expires_at)
                             VALUES ($1, $2, $3, $4, $5)")
                    .bind(&reservation_id)
                    .bind(job.repo_id)
                    .bind(org)
                    .bind(size)
                    .bind(expires_at),
                execute
            )?;
        }
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO ci_artifact_pending_objects
                    (upload_id, pipeline_id, job_id, storage_path, expires_at, cleanup_after)
                 VALUES ($1, $2, $3, $4, $5, $6)"
            )
            .bind(&reservation_id)
            .bind(job.pipeline_id)
            .bind(job_id)
            .bind(&location)
            .bind(expires_at)
            .bind(cleanup_after),
            execute
        )?;
        tx.commit().await?;
        Ok(RunnerArtifactReservation {
            job,
            job_id,
            reservation_id,
            name: name.to_owned(),
            size,
            expires_at,
            location,
        })
    }

    pub async fn finalize_runner_artifact(
        &self,
        reservation: &RunnerArtifactReservation,
        token: &str,
        digest: &str,
    ) -> Result<i64, RunnerArtifactError> {
        let job = &reservation.job;
        let mut tx = self.begin_storage_transaction().await?;
        let quota = tx.lock_artifact_storage(job).await?;
        let at = Timestamp::now().as_millisecond();
        if reservation.expires_at <= at {
            return Err(RunnerArtifactError::ReservationExpired);
        }
        if let Some(org) = job.root_org_id {
            let reserved: Option<i64> = storage_query!(
                &mut tx,
                sqlx::query_scalar("DELETE FROM storage_upload_reservations
                    WHERE id = $1 AND repo_id = $2 AND org_id = $3 AND expires_at > $4 RETURNING size_bytes")
                    .bind(&reservation.reservation_id)
                    .bind(job.repo_id)
                    .bind(org)
                    .bind(at),
                fetch_optional
            )?;
            if reserved != Some(reservation.size) {
                return Err(RunnerArtifactError::ReservationExpired);
            }
            // Recheck under the root lock in case an administrator changed the
            // quota or another admitted writer changed usage while bytes staged.
            tx.check_artifact_quota(job, org, quota, reservation.size)
                .await?;
        }
        tx.check_artifact_lease(job, reservation.job_id, &runner_job_token_hash(token))
            .await?;
        let pending: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM ci_artifact_pending_objects
                 WHERE upload_id = $1 AND storage_path = $2 AND expires_at > $3
                   AND cleanup_lease_until = 0 RETURNING upload_id"
            )
            .bind(&reservation.reservation_id)
            .bind(&reservation.location)
            .bind(Timestamp::now().as_millisecond()),
            fetch_optional
        )?;
        if pending.is_none() {
            return Err(RunnerArtifactError::ReservationExpired);
        }
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO ci_artifacts
                    (pipeline_id, job_id, name, size_bytes, storage_path, created_at, sha256)
                 VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id"
            )
            .bind(job.pipeline_id)
            .bind(reservation.job_id)
            .bind(&reservation.name)
            .bind(reservation.size)
            .bind(&reservation.location)
            .bind(now())
            .bind(digest),
            fetch_one
        )?;
        tx.commit()
            .await
            .map_err(RunnerArtifactError::CommitUncertain)?;
        Ok(id)
    }

    /// Resolve a failed COMMIT acknowledgement before deciding whether to delete
    /// the payload. The repository lock waits for the publishing transaction to finish.
    pub async fn recover_runner_artifact(
        &self,
        reservation: &RunnerArtifactReservation,
    ) -> Result<Option<i64>> {
        let mut tx = self.begin_storage_transaction().await?;
        tx.lock_artifact_repository(reservation.job.repo_id).await?;
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT id FROM ci_artifacts
                WHERE pipeline_id = $1 AND job_id = $2 AND storage_path = $3"
            )
            .bind(reservation.job.pipeline_id)
            .bind(reservation.job_id)
            .bind(&reservation.location),
            fetch_optional
        )?;
        Ok(id)
    }

    pub async fn abandon_runner_artifact(
        &self,
        reservation: &RunnerArtifactReservation,
        publication_finished: bool,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        if reservation.job.root_org_id.is_some() {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "DELETE FROM storage_upload_reservations WHERE id = $1 AND repo_id = $2"
                )
                .bind(&reservation.reservation_id)
                .bind(reservation.job.repo_id),
                execute
            )?;
        }
        if publication_finished {
            // Cut off finalization before asking a collector to remove bytes.
            // A timed-out or ambiguous S3 write keeps its original grace period.
            storage_query!(
                &mut tx,
                sqlx::query(
                    "UPDATE ci_artifact_pending_objects SET expires_at = $2, cleanup_after = $2
                     WHERE upload_id = $1 AND cleanup_lease_until = 0 AND cleanup_after > $2"
                )
                .bind(&reservation.reservation_id)
                .bind(Timestamp::now().as_millisecond()),
                execute
            )?;
        }
        tx.commit()
            .await
            .context("release runner artifact quota reservation")
    }

    pub async fn claim_runner_artifact_cleanup(
        &self,
        at: Timestamp,
    ) -> Result<Vec<RunnerArtifactCleanup>> {
        self.require_write_access()?;
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE ci_artifact_pending_objects SET cleanup_lease_until = $2
             WHERE upload_id IN (
                SELECT upload_id FROM ci_artifact_pending_objects
                WHERE expires_at <= $1 AND cleanup_after <= $1 AND cleanup_lease_until <= $1
                ORDER BY cleanup_after, upload_id LIMIT 32{lock}
             ) AND expires_at <= $1 AND cleanup_after <= $1 AND cleanup_lease_until <= $1
             RETURNING upload_id, pipeline_id, job_id, storage_path, cleanup_lease_until"
        );
        macro_rules! claim {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(at.as_millisecond())
                    .bind((at + CLEANUP_LEASE).as_millisecond())
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => claim!(pool),
            Pool::Postgres(pool) => claim!(pool),
        }
        .context("claim expired runner artifact uploads")
    }

    pub async fn runner_artifact_in_use(&self, cleanup: &RunnerArtifactCleanup) -> Result<bool> {
        let (remote, _) = cleanup
            .object()
            .context("invalid pending artifact location")?;
        let name = cleanup
            .object_name()
            .context("invalid pending artifact basename")?;
        // Local metadata may store an absolute path; a basename with the
        // same owner and backend resolves to the exact same bytes.
        let sql = "
            SELECT EXISTS (SELECT 1 FROM ci_artifacts
                WHERE pipeline_id = $1 AND job_id = $2 AND (
                    storage_path = $3 OR ((storage_path LIKE 's3:%') = $4
                    AND (storage_path = $5 OR storage_path LIKE $6))))";
        let suffix = format!("%/{name}");
        macro_rules! referenced {
            ($pool:expr) => {
                sqlx::query_scalar(sql)
                    .bind(cleanup.pipeline_id)
                    .bind(cleanup.job_id)
                    .bind(&cleanup.storage_path)
                    .bind(remote)
                    .bind(name)
                    .bind(&suffix)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => referenced!(pool),
            Pool::Postgres(pool) => referenced!(pool),
        }
        .context("check pending runner artifact references")
    }

    pub async fn finish_runner_artifact_cleanup(
        &self,
        cleanup: &RunnerArtifactCleanup,
        retry_at: Option<Timestamp>,
    ) -> Result<()> {
        self.require_write_access()?;
        macro_rules! finish {
            ($pool:expr) => {
                if let Some(retry_at) = retry_at {
                    sqlx::query(
                        "UPDATE ci_artifact_pending_objects SET cleanup_after = $3, cleanup_lease_until = 0
                         WHERE upload_id = $1 AND cleanup_lease_until = $2"
                    )
                    .bind(&cleanup.upload_id)
                    .bind(cleanup.cleanup_lease_until)
                    .bind(retry_at.as_millisecond())
                    .execute($pool)
                    .await
                    .map(|_| ())
                } else {
                    sqlx::query(
                        "DELETE FROM ci_artifact_pending_objects
                         WHERE upload_id = $1 AND cleanup_lease_until = $2"
                    )
                    .bind(&cleanup.upload_id)
                    .bind(cleanup.cleanup_lease_until)
                    .execute($pool)
                    .await
                    .map(|_| ())
                }
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => finish!(pool),
            Pool::Postgres(pool) => finish!(pool),
        }
        .context("finish runner artifact cleanup")
    }
}

impl UploadTransaction {
    async fn lock_artifact_repository(&mut self, repo_id: i64) -> Result<(), sqlx::Error> {
        if let Self::Postgres(tx) = self {
            // Exclude repository writes and quota updates while allowing
            // deployment creation to check its repository foreign key.
            sqlx::query("SELECT id FROM repos WHERE id = $1 FOR NO KEY UPDATE")
                .bind(repo_id)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }

    async fn lock_artifact_storage(
        &mut self,
        job: &ArtifactJob,
    ) -> Result<i64, RunnerArtifactError> {
        if let Self::Postgres(tx) = self {
            sqlx::query("SELECT id FROM repos WHERE id = $1 FOR SHARE")
                .bind(job.repo_id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(RunnerArtifactError::ReservationExpired)?;
        }
        if storage_query!(
            self,
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)"
            ),
            fetch_one
        )? {
            return Err(RunnerArtifactError::Maintenance);
        }
        let Some(org) = job.root_org_id else {
            return Ok(0);
        };
        let sql = self.locking_sql(
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR UPDATE",
        );
        storage_query!(self, sqlx::query_scalar(sql).bind(org), fetch_optional)?
            .ok_or(RunnerArtifactError::ReservationExpired)
    }

    async fn check_artifact_quota(
        &mut self,
        job: &ArtifactJob,
        org: i64,
        quota: i64,
        size: i64,
    ) -> Result<(), RunnerArtifactError> {
        if quota > 0
            && size > 0
            && !self
                .organization_storage_fits(&job.workspace_id, org, quota, size.into())
                .await?
        {
            return Err(RunnerArtifactError::QuotaExceeded);
        }
        Ok(())
    }

    async fn check_artifact_lease(
        &mut self,
        job: &ArtifactJob,
        job_id: i64,
        hash: &str,
    ) -> Result<(), RunnerArtifactError> {
        if let Self::Postgres(tx) = self {
            // Runner deletion takes the runner lock before clearing job FKs.
            // Pipeline cancellation takes the pipeline lock before changing jobs.
            for (lock, id) in [
                (
                    "SELECT id FROM runners WHERE id = $1 FOR SHARE",
                    job.runner_id,
                ),
                (
                    "SELECT id FROM pipelines WHERE id = $1 FOR SHARE",
                    job.pipeline_id,
                ),
                ("SELECT id FROM jobs WHERE id = $1 FOR SHARE", job_id),
            ] {
                sqlx::query(lock).bind(id).execute(&mut **tx).await?;
            }
        }
        if self.active_artifact_job(job_id, hash).await? != *job {
            return Err(RunnerArtifactError::LeaseLost);
        }
        Ok(())
    }

    async fn active_artifact_job(
        &mut self,
        job_id: i64,
        hash: &str,
    ) -> Result<ArtifactJob, RunnerArtifactError> {
        let sql = format!(
            "SELECT p.id AS pipeline_id, rr.id AS runner_id, r.id AS repo_id, w.workspace_id,
                    CASE WHEN w.kind = 'organization' THEN w.owner_id END AS root_org_id
             FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
             JOIN repos r ON r.id = p.repo_id
             JOIN repository_workspaces w ON w.repo_id = r.id
             JOIN runners rr ON rr.id = j.runner_id AND {RUNNER_JOB_SCOPE}
             WHERE {ACTIVE_JOB} AND {DISPATCHABLE_RUNNER_PIPELINE}"
        );
        storage_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(job_id)
                .bind(hash)
                .bind(Timestamp::now().as_millisecond()),
            fetch_optional
        )?
        .ok_or(RunnerArtifactError::LeaseLost)
    }
}
