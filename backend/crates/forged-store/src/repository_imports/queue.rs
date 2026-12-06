use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{SecondsFormat, TimeDelta, Utc};
use sqlx::QueryBuilder;

use crate::{
    AccountCredential, LoginContext, PendingRepository, RepositoryCreationError, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_creation::{
        RepositoryReservation, lock_repository_creator, record_creation, reserve_repository,
    },
};

use super::ImportDestination;

pub enum ImportAdmission {
    Accepted(i64),
    Exists,
    InProgress,
}

pub struct ImportBatch {
    pub id: String,
    pub admissions: Vec<ImportAdmission>,
}

const LEASE: TimeDelta = TimeDelta::minutes(3);
const INTERRUPTED: &str =
    "repository import interrupted; submit it again with a valid source token";

impl Store {
    /// Reserve the batch and its active names together before returning import IDs.
    pub async fn enqueue_repository_imports(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        destination: &ImportDestination,
        candidates: &[(&str, &str)],
    ) -> Result<ImportBatch, RepositoryCreationError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin repository import batch")?;
        let (actor, _) = lock_repository_creator(&mut tx, actor_id, credential).await?;
        destination.ensure_current(&mut tx, &actor).await?;
        let existing = destination.existing(&mut tx).await?;
        let mut entropy = [0_u8; 16];
        getrandom::fill(&mut entropy)
            .map_err(|_| anyhow::anyhow!("secure randomness unavailable"))?;
        let id = hex::encode(entropy);
        let at = Utc::now();
        let created = at.to_rfc3339_opts(SecondsFormat::Nanos, true);
        storage_query!(
            &mut tx,
            sqlx::query("INSERT INTO repository_import_batches (id, lease_until) VALUES ($1, $2)")
                .bind(&id)
                .bind((at + LEASE).timestamp_millis()),
            execute
        )
        .context("create repository import batch")?;

        let scope = destination.scope();
        let names: Vec<_> = candidates
            .iter()
            .map(|(name, url)| (name.to_ascii_lowercase(), *url))
            .collect();
        let mut reserved = HashMap::new();
        for chunk in names.chunks(128) {
            let rows: Vec<_> = chunk
                .iter()
                .filter(|(name, _)| !existing.contains(name))
                .collect();
            if rows.is_empty() {
                continue;
            }
            macro_rules! insert {
                ($db:ident) => {{
                    let mut query = QueryBuilder::new("INSERT INTO imports
                        (user_id, source_url, status, created_at, batch_id, destination_scope, destination_name) ");
                    query.push_values(rows, |mut row, (name, url)| {
                        row.push_bind(actor.id).push_bind(*url).push("'pending'")
                            .push_bind(&created).push_bind(&id).push_bind(&scope).push_bind(name);
                    });
                    query.push(" ON CONFLICT DO NOTHING RETURNING destination_name, id");
                    query.build_query_as::<(String, i64)>().fetch_all(&mut **$db).await
                }};
            }
            let stored = match &mut tx {
                UploadTransaction::Sqlite(db) => insert!(db),
                UploadTransaction::Postgres(db) => insert!(db),
            }
            .context("reserve repository import destinations")?;
            reserved.extend(stored);
        }
        if reserved.is_empty() {
            tx.close_import_batch(&id).await?;
        }
        let admissions = names
            .into_iter()
            .map(|(name, _)| {
                if existing.contains(&name) {
                    ImportAdmission::Exists
                } else {
                    reserved
                        .remove(&name)
                        .map_or(ImportAdmission::InProgress, ImportAdmission::Accepted)
                }
            })
            .collect();
        tx.commit()
            .await
            .context("commit repository import batch")?;
        Ok(ImportBatch { id, admissions })
    }

    pub async fn claim_repository_import(
        &self,
        batch: &str,
        job: i64,
        actor_id: i64,
        credentials: AccountCredential<'_>,
        destination: &ImportDestination,
    ) -> Result<bool, RepositoryCreationError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin repository import claim")?;
        let (actor, _) = lock_repository_creator(&mut tx, actor_id, credentials).await?;
        destination.ensure_current(&mut tx, &actor).await?;
        if !tx.lock_live_import_batch(batch).await? {
            return Ok(false);
        }
        let changed: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE imports SET status = 'running'
                 WHERE batch_id = $1 AND id = $2 AND user_id = $3 AND status = 'pending'
                 RETURNING id"
            )
            .bind(batch)
            .bind(job)
            .bind(actor.id),
            fetch_optional
        )
        .context("claim repository import")?;
        tx.commit()
            .await
            .context("commit repository import claim")?;
        Ok(changed.is_some())
    }

    pub async fn renew_repository_import_batch(&self, batch: &str) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let at = Utc::now();
        let tracked: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE repository_import_batches SET lease_until = $2
                 WHERE id = $1 AND lease_until > $3 RETURNING id"
            )
            .bind(batch)
            .bind((at + LEASE).timestamp_millis())
            .bind(at.timestamp_millis()),
            fetch_optional
        )
        .context("extend repository import lease")?;
        tx.commit().await.context("commit import lease extension")?;
        Ok(tracked.is_some())
    }

    pub async fn close_repository_import_batch(&self, batch: &str) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        tx.close_import_batch(batch).await?;
        tx.commit().await.context("close repository import batch")
    }

    pub async fn recover_expired_repository_imports(&self) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = tx.locking_sql(
            "SELECT id FROM repository_import_batches WHERE lease_until <= $1 ORDER BY lease_until, id LIMIT 8",
            "SELECT id FROM repository_import_batches WHERE lease_until <= $1 ORDER BY lease_until, id LIMIT 8 FOR UPDATE SKIP LOCKED",
        );
        let expired: Vec<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sql).bind(Utc::now().timestamp_millis()),
            fetch_all
        )
        .context("find abandoned repository imports")?;
        for id in expired {
            tx.close_import_batch(&id).await?;
        }
        tx.commit()
            .await
            .context("recover abandoned repository imports")
    }

    pub async fn begin_imported_repository(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        job: ImportedRepository<'_>,
        durable_id: bool,
    ) -> Result<PendingRepository, RepositoryCreationError> {
        let reserved_id = self.reserve_repository_id(durable_id).await?;
        let mut tx = self
            .begin_repository_transaction(durable_id)
            .await
            .context("begin imported repository publication")?;
        job.destination
            .lock_delegated_accounts(&mut tx, actor_id)
            .await?;
        let (actor, _) = lock_repository_creator(&mut tx, actor_id, credential).await?;
        job.destination.lock_organization_quota(&mut tx).await?;
        job.destination.ensure_current(&mut tx, &actor).await?;
        if !tx.lock_live_import_batch(job.batch).await? {
            return Err(RepositoryCreationError::Unavailable(anyhow::anyhow!(
                "repository import lease expired"
            )));
        }
        let job_sql = tx.locking_sql(
            "SELECT id FROM imports WHERE id = $1 AND user_id = $2 AND batch_id = $3
             AND destination_scope = $4 AND destination_name = $5 AND status = 'running'",
            "SELECT id FROM imports WHERE id = $1 AND user_id = $2 AND batch_id = $3
             AND destination_scope = $4 AND destination_name = $5 AND status = 'running' FOR UPDATE",
        );
        let active: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(job_sql)
                .bind(job.id)
                .bind(actor.id)
                .bind(job.batch)
                .bind(job.destination.scope())
                .bind(job.name.to_ascii_lowercase()),
            fetch_optional
        )
        .context("lock active repository import")?;
        active.context("repository import no longer holds the destination")?;
        let (owner, org) = job.destination.ids(actor.id);
        let at = Utc::now();
        let repo = reserve_repository(
            &mut tx,
            owner,
            RepositoryReservation {
                org_id: org,
                namespace: job.destination.namespace.clone(),
                name: job.name,
                description: job.description,
                private: true,
                default_branch: job.default_branch,
                parent_id: None,
            },
            at,
            reserved_id,
        )
        .await?;
        record_creation(
            &mut tx,
            &repo,
            &actor,
            job.request,
            &at.to_rfc3339_opts(SecondsFormat::Nanos, true),
        )
        .await?;
        Ok(PendingRepository::new(tx, repo))
    }
}

pub struct ImportedRepository<'a> {
    pub batch: &'a str,
    pub id: i64,
    pub destination: &'a ImportDestination,
    pub name: &'a str,
    pub description: &'a str,
    pub default_branch: &'a str,
    pub request: LoginContext<'a>,
}

impl UploadTransaction {
    async fn lock_live_import_batch(&mut self, batch: &str) -> Result<bool> {
        let sql = self.locking_sql(
            "SELECT id FROM repository_import_batches WHERE id = $1 AND lease_until > $2",
            "SELECT id FROM repository_import_batches WHERE id = $1 AND lease_until > $2 FOR SHARE",
        );
        let id: Option<String> = storage_query!(
            self,
            sqlx::query_scalar(sql)
                .bind(batch)
                .bind(Utc::now().timestamp_millis()),
            fetch_optional
        )
        .context("verify repository import lease")?;
        Ok(id.is_some())
    }

    async fn close_import_batch(&mut self, batch: &str) -> Result<()> {
        let sql = self.locking_sql(
            "SELECT id FROM repository_import_batches WHERE id = $1",
            "SELECT id FROM repository_import_batches WHERE id = $1 FOR UPDATE",
        );
        let locked: Option<String> = storage_query!(
            &mut *self,
            sqlx::query_scalar(sql).bind(batch),
            fetch_optional
        )
        .context("lock finished repository import batch")?;
        if locked.is_none() {
            return Ok(());
        }
        storage_query!(
            &mut *self,
            sqlx::query(
                "UPDATE imports SET status = 'failure', error = $2, finished_at = $3
                         WHERE batch_id = $1 AND status IN ('pending','running')"
            )
            .bind(batch)
            .bind(INTERRUPTED)
            .bind(now()),
            execute
        )
        .context("fail unfinished repository imports")?;
        storage_query!(
            self,
            sqlx::query("DELETE FROM repository_import_batches WHERE id = $1").bind(batch),
            execute
        )
        .context("remove completed import lease")?;
        Ok(())
    }
}
