mod trash;

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::{
    AccountCredential, LoginContext, Pool, Store,
    account_credentials::read_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    site_settings::lock_site_admin,
};

pub use trash::{StorageTrashItem, TrashedAccount, TrashedRepository};

const JOB_KINDS: [&str; 8] = [
    "scrub",
    "orphan_gc",
    "log_prune",
    "artifact_prune",
    "trash_purge",
    "repo_size",
    "fsck",
    "backup_mirror",
];

#[derive(Serialize, sqlx::FromRow)]
struct StorageJob {
    id: i64,
    kind: String,
    started_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    finished_at: String,
    status: String,
    items_seen: i64,
    items_acted: i64,
    notes: String,
}

#[derive(Serialize, sqlx::FromRow)]
struct BackupMirrorRun {
    id: i64,
    target: String,
    backup_file: String,
    started_at: String,
    finished_at: String,
    status: String,
    bytes_sent: i64,
    notes: String,
}

#[derive(Serialize, sqlx::FromRow)]
struct UnhealthyRepository {
    repo_id: i64,
    owner: String,
    name: String,
    last_fsck_at: String,
    last_fsck_msg: String,
}

#[derive(Serialize)]
pub struct StorageOverview {
    recent_jobs: Vec<StorageJob>,
    backup_mirrors: Vec<BackupMirrorRun>,
    unhealthy_repos: Vec<UnhealthyRepository>,
    last_run: BTreeMap<&'static str, Option<StorageJob>>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct UserQuotaUsage {
    used_bytes: i64,
    limit_bytes: i64,
    unlimited: bool,
}

pub enum StorageAdminChange {
    ClearRepositoryHealth(i64),
    SetUserQuota { id: i64, bytes: i64 },
    RestorePackage(i64),
}

#[derive(Debug)]
pub enum StorageAdminError {
    Forbidden,
    NotFound,
    Conflict,
    InvalidQuota,
    Database(anyhow::Error),
}

impl From<anyhow::Error> for StorageAdminError {
    fn from(error: anyhow::Error) -> Self {
        Self::Database(error)
    }
}

impl From<sqlx::Error> for StorageAdminError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

impl Store {
    pub async fn recheck_storage_admin(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<(), StorageAdminError> {
        let tx = self.begin_storage_admin_read(actor_id, credential).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn storage_overview(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<StorageOverview, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor_id, credential).await?;
        let recent_jobs = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT id, kind, started_at, finished_at, status, items_seen, items_acted, notes
                 FROM storage_jobs ORDER BY id DESC LIMIT 50"
            ),
            fetch_all
        )?;
        let backup_mirrors = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT id, target, backup_file, started_at, finished_at, status, bytes_sent, notes
                 FROM backup_mirror_runs ORDER BY id DESC LIMIT 20"
            ),
            fetch_all
        )?;
        let unhealthy_repos = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT h.repo_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                        r.name, h.last_fsck_at, h.last_fsck_msg
                 FROM repo_health h JOIN repos r ON h.repo_id = r.id
                 JOIN users u ON r.owner_id = u.id LEFT JOIN orgs o ON r.org_id = o.id
                 WHERE h.needs_attention = 1 ORDER BY h.repo_id"
            ),
            fetch_all
        )?;
        let latest = storage_query!(
            &mut tx,
            sqlx::query_as::<_, StorageJob>(
                "SELECT j.id, j.kind, j.started_at, j.finished_at, j.status,
                        j.items_seen, j.items_acted, j.notes
                 FROM storage_jobs j JOIN (
                     SELECT MAX(id) AS id FROM storage_jobs GROUP BY kind
                 ) latest ON j.id = latest.id"
            ),
            fetch_all
        )?;
        tx.commit().await?;

        let mut last_run: BTreeMap<_, _> = JOB_KINDS.into_iter().map(|kind| (kind, None)).collect();
        for job in latest {
            if let Some(entry) = last_run.get_mut(job.kind.as_str()) {
                *entry = Some(job);
            }
        }
        Ok(StorageOverview {
            recent_jobs,
            backup_mirrors,
            unhealthy_repos,
            last_run,
        })
    }

    pub async fn user_quota_usage(&self, id: i64) -> Result<Option<UserQuotaUsage>> {
        let sql = "SELECT CAST(COALESCE((
                       SELECT SUM(r.size_bytes) FROM repos r
                       WHERE r.owner_id = u.id AND r.org_id IS NULL AND r.deleted_at = ''
                   ), 0) AS BIGINT) AS used_bytes,
                   u.quota_bytes AS limit_bytes, u.quota_bytes = 0 AS unlimited
                   FROM users u WHERE u.id = $1 AND u.deleted_at = '' AND u.retired_at = ''";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).bind(id).fetch_optional(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).bind(id).fetch_optional(pool).await,
        }
        .context("read personal storage quota")
    }

    pub async fn change_storage_admin(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        request: LoginContext<'_>,
        change: StorageAdminChange,
    ) -> Result<(), StorageAdminError> {
        let mut tx = self.begin_site_write_transaction().await?;
        let admin = lock_site_admin(&mut tx, actor_id, credential)
            .await?
            .ok_or(StorageAdminError::Forbidden)?;
        let (action, target, id, detail) = match change {
            StorageAdminChange::ClearRepositoryHealth(id) => {
                storage_query!(
                    &mut tx,
                    sqlx::query("UPDATE repo_health SET needs_attention = 0 WHERE repo_id = $1")
                        .bind(id),
                    execute
                )?;
                ("repo.health.clear", "repo", id, None)
            }
            StorageAdminChange::SetUserQuota { id, bytes } => {
                if bytes < 0 {
                    return Err(StorageAdminError::InvalidQuota);
                }
                let updated = storage_query!(
                    &mut tx,
                    sqlx::query_scalar::<_, i64>(
                        "UPDATE users SET quota_bytes = $2
                         WHERE id = $1 AND retired_at = '' RETURNING id"
                    )
                    .bind(id)
                    .bind(bytes),
                    fetch_optional
                )?;
                if updated.is_none() {
                    return Err(StorageAdminError::NotFound);
                }
                (
                    "quota.user.set",
                    "user",
                    id,
                    Some(json!({ "quota_bytes": bytes })),
                )
            }
            StorageAdminChange::RestorePackage(id) => {
                trash::restore_package(&mut tx, id).await?;
                ("trash.restore", "package", id, None)
            }
        };
        audit_storage_change(
            &mut tx,
            (actor_id, &admin),
            request,
            action,
            (target, id),
            detail,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn begin_storage_admin_read(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, StorageAdminError> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let is_admin: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND is_admin <> 0
                                AND deleted_at = '' AND retired_at = '')"
            )
            .bind(actor_id),
            fetch_one
        )?;
        if !is_admin || !read_account_credential(&mut tx, actor_id, credential).await? {
            return Err(StorageAdminError::Forbidden);
        }
        Ok(tx)
    }
}

async fn audit_storage_change(
    tx: &mut UploadTransaction,
    (actor_id, admin): (i64, &str),
    request: LoginContext<'_>,
    action: &str,
    (target, id): (&str, i64),
    detail: Option<serde_json::Value>,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events
             (ts, actor_id, actor_name, action, target_type, target_id, ip, user_agent, detail)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
        )
        .bind(now())
        .bind(actor_id)
        .bind(admin)
        .bind(action)
        .bind(target)
        .bind(id)
        .bind(request.ip)
        .bind(request.user_agent)
        .bind(detail.map_or_else(String::new, |value| value.to_string())),
        execute
    )
    .context("audit storage administration")?;
    Ok(())
}
