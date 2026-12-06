use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, TimeDelta, Utc};
use serde::Serialize;

use crate::{
    AccountCredential, LoginContext, Store,
    accounts::{account_deletion_timestamp, enable_trashed_account},
    lfs_write::{UploadTransaction, storage_query},
    site_settings::lock_site_admin,
};

use super::{StorageAdminError, audit_storage_change};

#[derive(Serialize, sqlx::FromRow)]
pub struct StorageTrashItem {
    kind: String,
    id: i64,
    owner: String,
    name: String,
    deleted_at: String,
    size_bytes: i64,
    #[sqlx(default)]
    purge_at: String,
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct TrashedRepository {
    pub id: i64,
    pub owner: String,
    pub name: String,
}

#[derive(PartialEq, Eq)]
pub struct TrashedAccount {
    deleted_at: String,
    pub repositories: Vec<TrashedRepository>,
}

impl Store {
    pub async fn storage_trash(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        retain_days: i64,
    ) -> Result<Vec<StorageTrashItem>, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor_id, credential).await?;
        let entries = storage_query!(
            &mut tx,
            sqlx::query_as::<_, StorageTrashItem>(
                "SELECT 'repo' AS kind, r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                        r.name, r.deleted_at, r.size_bytes
                 FROM repos r JOIN users u ON u.id = r.owner_id
                 LEFT JOIN orgs o ON o.id = r.org_id WHERE r.deleted_at <> ''
                 UNION ALL
                 SELECT 'user', id, '', CAST(username AS TEXT), deleted_at, CAST(0 AS BIGINT)
                 FROM users WHERE deleted_at <> '' AND retired_at = ''
                 UNION ALL
                 SELECT 'package', id, owner_login, name, deleted_at, CAST(0 AS BIGINT)
                 FROM packages WHERE deleted_at <> ''"
            ),
            fetch_all
        )?;
        tx.commit().await?;

        let days = if retain_days > 0 { retain_days } else { 30 };
        let retention = TimeDelta::try_days(days);
        let mut dated: Vec<_> = entries
            .into_iter()
            .map(|mut entry| {
                let removed_at = DateTime::parse_from_rfc3339(&entry.deleted_at)
                    .ok()
                    .map(|date| date.with_timezone(&Utc));
                if let Some(date) = removed_at {
                    entry.purge_at = retention
                        .and_then(|retention| date.checked_add_signed(retention))
                        .filter(|date| date.year() <= 9999)
                        .map_or_else(|| "9999-12-31T23:59:59Z".into(), |date| date.to_rfc3339());
                }
                (removed_at, entry)
            })
            .collect();
        dated.sort_unstable_by(|(left_date, left), (right_date, right)| {
            left_date
                .cmp(right_date)
                .then(left.kind.cmp(&right.kind))
                .then(left.id.cmp(&right.id))
        });
        Ok(dated.into_iter().map(|(_, entry)| entry).collect())
    }

    pub async fn trashed_storage_account(
        &self,
        id: i64,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<Option<TrashedAccount>, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor_id, credential).await?;
        let account = trashed_account(&mut tx, id).await?;
        tx.commit().await?;
        Ok(account)
    }

    pub async fn restore_storage_account(
        &self,
        id: i64,
        actor_id: i64,
        credential: AccountCredential<'_>,
        request: LoginContext<'_>,
        expected: &TrashedAccount,
    ) -> Result<(), StorageAdminError> {
        let mut tx = self.begin_site_write_transaction().await?;
        let admin = lock_site_admin(&mut tx, actor_id, credential)
            .await?
            .ok_or(StorageAdminError::Forbidden)?;
        if trashed_account(&mut tx, id).await?.as_ref() != Some(expected) {
            return Err(StorageAdminError::Conflict);
        }
        enable_trashed_account(&mut tx, id, &expected.deleted_at).await?;
        audit_storage_change(
            &mut tx,
            (actor_id, &admin),
            request,
            "trash.restore",
            ("user", id),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn trashed_account(tx: &mut UploadTransaction, id: i64) -> Result<Option<TrashedAccount>> {
    let Some(deleted_at) = account_deletion_timestamp(tx, id)
        .await?
        .filter(|at| !at.is_empty())
    else {
        return Ok(None);
    };
    let repositories = storage_query!(
        tx,
        sqlx::query_as(
            "SELECT r.id, CAST(u.username AS TEXT) AS owner, r.name FROM repos r
             JOIN users u ON u.id = r.owner_id
             WHERE r.owner_id = $1 AND r.org_id IS NULL AND r.deleted_at = $2 ORDER BY r.id"
        )
        .bind(id)
        .bind(&deleted_at),
        fetch_all
    )
    .context("find repositories in the account trash")?;
    Ok(Some(TrashedAccount {
        deleted_at,
        repositories,
    }))
}

pub(super) async fn restore_package(
    tx: &mut UploadTransaction,
    id: i64,
) -> Result<(), StorageAdminError> {
    let updated = storage_query!(
        tx,
        sqlx::query_scalar::<_, i64>(
            "UPDATE packages SET deleted_at = '' WHERE id = $1 AND deleted_at <> '' RETURNING id"
        )
        .bind(id),
        fetch_optional
    )?;
    updated.map(|_| ()).ok_or(StorageAdminError::NotFound)
}
