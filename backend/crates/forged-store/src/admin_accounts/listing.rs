use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    AccountCredential, ReadableRepository, StorageAdminError, Store,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(Serialize)]
pub struct AdminPage<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct AdminDirectoryUser {
    id: i64,
    username: String,
    email: String,
    is_admin: bool,
    created_at: String,
    last_login_at: String,
}

#[derive(Serialize)]
pub struct AdminActivityItem {
    id: i64,
    actor: String,
    kind: String,
    payload: Option<Map<String, Value>>,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct ActivityRow {
    id: i64,
    actor: String,
    kind: String,
    payload: String,
    created_at: String,
}

impl From<ActivityRow> for AdminActivityItem {
    fn from(row: ActivityRow) -> Self {
        Self {
            id: row.id,
            actor: row.actor,
            kind: row.kind,
            payload: serde_json::from_str(&row.payload).ok(),
            created_at: row.created_at,
        }
    }
}

impl Store {
    pub async fn admin_list_users(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        limit: i64,
        offset: i64,
    ) -> Result<AdminPage<AdminDirectoryUser>, StorageAdminError> {
        let (limit, offset) = pagination(limit, offset, 50, 200);
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let total = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM users WHERE deleted_at = '' AND retired_at = ''"
            ),
            fetch_one
        )?;
        let items = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT id, CAST(username AS TEXT) AS username, CAST(email AS TEXT) AS email,
                        is_admin <> 0 AS is_admin, created_at, COALESCE(last_login_at, '') AS last_login_at
                 FROM users WHERE deleted_at = '' AND retired_at = '' ORDER BY id LIMIT $1 OFFSET $2"
            ).bind(limit).bind(offset), fetch_all
        )?;
        tx.commit().await?;
        Ok(AdminPage {
            items,
            total,
            limit,
            offset,
        })
    }

    pub async fn admin_list_repositories(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        limit: i64,
        offset: i64,
    ) -> Result<AdminPage<ReadableRepository>, StorageAdminError> {
        let (limit, offset) = pagination(limit, offset, 50, 200);
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let total = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT COUNT(*) FROM repos"),
            fetch_one
        )?;
        let mut items: Vec<ReadableRepository> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
                        r.name, r.description, r.is_private <> 0 AS is_private,
                        r.is_archived <> 0 AS is_archived, r.wiki_enabled <> 0 AS wiki_enabled,
                        r.parent_id, r.default_branch, r.updated_at, FALSE AS can_write
                 FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
                 ORDER BY r.updated_at DESC, r.id DESC LIMIT $1 OFFSET $2"
            )
            .bind(limit)
            .bind(offset),
            fetch_all
        )?;
        for repo in &mut items {
            repo.normalize_updated_at();
        }
        tx.commit().await?;
        Ok(AdminPage {
            items,
            total,
            limit,
            offset,
        })
    }

    pub async fn admin_list_activity(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        limit: i64,
        offset: i64,
    ) -> Result<AdminPage<AdminActivityItem>, StorageAdminError> {
        let (limit, offset) = pagination(limit, offset, 100, 500);
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let total = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT COUNT(*) FROM activity_log"),
            fetch_one
        )?;
        let rows: Vec<ActivityRow> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT a.id, COALESCE(CAST(u.username AS TEXT), '') AS actor, a.kind, a.payload, a.created_at
                 FROM activity_log a LEFT JOIN users u ON u.id = a.actor_id
                 ORDER BY a.created_at DESC, a.id DESC LIMIT $1 OFFSET $2"
            ).bind(limit).bind(offset), fetch_all
        )?;
        tx.commit().await?;
        Ok(AdminPage {
            items: rows.into_iter().map(Into::into).collect(),
            total,
            limit,
            offset,
        })
    }
}

fn pagination(limit: i64, offset: i64, fallback: i64, maximum: i64) -> (i64, i64) {
    let limit = if limit > 0 {
        limit.min(maximum)
    } else {
        fallback
    };
    (limit, offset.max(0))
}
