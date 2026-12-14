use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    AccountCredential, Identity, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::{optional_seconds, seconds},
};

const NOTIFICATION_ACCESS: &str = "
    n.user_id = $1 AND EXISTS (
        SELECT 1 FROM users u
        WHERE u.id = n.user_id AND u.id > 0 AND u.deleted_at = '' AND u.retired_at = ''
          AND (n.repo_id IS NULL OR EXISTS (
              SELECT 1 FROM repos r
              WHERE r.id = n.repo_id AND r.deleted_at = ''
                AND (r.is_private = 0
                    OR u.is_admin <> 0
                    OR (r.org_id IS NULL AND r.owner_id = u.id)
                    OR EXISTS (SELECT 1 FROM org_members m
                        WHERE m.org_id = r.org_id AND m.user_id = u.id AND m.role <> '')
                    OR EXISTS (SELECT 1 FROM repo_collaborators c
                        WHERE c.repo_id = r.id AND c.user_id = u.id))
          ))
    )";

#[derive(Serialize, sqlx::FromRow)]
pub struct InboxNotification {
    id: i64,
    kind: String,
    summary: String,
    url: String,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    #[serde(serialize_with = "optional_seconds")]
    read_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo_id: Option<i64>,
}

#[derive(Default, Deserialize, Serialize, sqlx::FromRow)]
#[serde(default)]
pub struct NotificationPreferences {
    #[serde(skip_deserializing)]
    pub user_id: i64,
    #[serde(deserialize_with = "null_as_default")]
    pub pr_assigned: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub pr_review_request: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub pr_comment: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub pr_merged: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub issue_assigned: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub issue_comment: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub issue_closed: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub push: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub ci_failed: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub ci_succeeded: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub digest_cadence: String,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

impl NotificationPreferences {
    fn for_new_user(user_id: i64) -> Self {
        Self {
            user_id,
            pr_assigned: true,
            pr_review_request: true,
            pr_comment: true,
            pr_merged: true,
            issue_assigned: true,
            issue_comment: true,
            ci_failed: true,
            digest_cadence: "off".to_owned(),
            ..Self::default()
        }
    }
}

macro_rules! notification_query {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

mod delivery;
mod events;
pub use delivery::{MailOutcome, NotificationMail};
pub(crate) use events::Event;

impl Store {
    pub async fn list_notifications(
        &self,
        actor_id: i64,
        unread_only: bool,
        limit: i64,
    ) -> Result<Vec<InboxNotification>> {
        let limit = if (1..=200).contains(&limit) {
            limit
        } else {
            50
        };
        let sql = format!(
            "SELECT n.id, n.kind, n.summary, n.url, n.created_at, n.read_at, n.repo_id
             FROM notifications n
             WHERE {NOTIFICATION_ACCESS} AND (NOT $2 OR n.read_at IS NULL)
             ORDER BY rtrim(n.created_at, 'Z') DESC, n.id DESC LIMIT $3"
        );
        notification_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(actor_id)
                .bind(unread_only)
                .bind(limit),
            fetch_all
        )
        .context("list notifications")
    }

    pub async fn unread_notification_count(&self, actor_id: i64) -> Result<i64> {
        let sql = format!(
            "SELECT COUNT(*) FROM notifications n
             WHERE {NOTIFICATION_ACCESS} AND n.read_at IS NULL"
        );
        notification_query!(
            self,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(actor_id),
            fetch_one
        )
        .context("count unread notifications")
    }

    pub async fn mark_notification_read(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<bool> {
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        let sql = format!(
            "UPDATE notifications AS n SET read_at = $2
             WHERE n.id = $3 AND {NOTIFICATION_ACCESS}
             RETURNING id"
        );
        let changed: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(actor.id)
                .bind(now())
                .bind(id),
            fetch_optional
        )
        .context("mark notification as read")?;
        tx.commit().await.context("commit notification read")?;
        Ok(changed.is_some())
    }

    pub async fn mark_all_notifications_read(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<()> {
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        let sql = format!(
            "UPDATE notifications AS n SET read_at = $2
             WHERE {NOTIFICATION_ACCESS} AND n.read_at IS NULL"
        );
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(actor.id)
                .bind(now()),
            execute
        )
        .context("mark all visible notifications as read")?;
        tx.commit().await.context("commit notification reads")
    }

    pub async fn notification_preferences(&self, user_id: i64) -> Result<NotificationPreferences> {
        let sql = "SELECT user_id, pr_assigned <> 0 AS pr_assigned,
                          pr_review_request <> 0 AS pr_review_request, pr_comment <> 0 AS pr_comment,
                          pr_merged <> 0 AS pr_merged, issue_assigned <> 0 AS issue_assigned,
                          issue_comment <> 0 AS issue_comment, issue_closed <> 0 AS issue_closed,
                          push <> 0 AS push, ci_failed <> 0 AS ci_failed,
                          ci_succeeded <> 0 AS ci_succeeded, digest_cadence
                   FROM notif_prefs WHERE user_id = $1";
        let preferences =
            notification_query!(self, sqlx::query_as(sql).bind(user_id), fetch_optional)
                .context("read notification preferences")?;
        Ok(preferences.unwrap_or_else(|| NotificationPreferences::for_new_user(user_id)))
    }

    pub async fn set_notification_preferences(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
        preferences: &NotificationPreferences,
    ) -> Result<()> {
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        let cadence = match preferences.digest_cadence.as_str() {
            "daily" => "daily",
            "weekly" => "weekly",
            _ => "off",
        };
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO notif_prefs
                     (user_id, pr_assigned, pr_review_request, pr_comment, pr_merged,
                      issue_assigned, issue_comment, issue_closed, push,
                      ci_failed, ci_succeeded, digest_cadence, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                 ON CONFLICT (user_id) DO UPDATE SET
                     pr_assigned = excluded.pr_assigned,
                     pr_review_request = excluded.pr_review_request,
                     pr_comment = excluded.pr_comment,
                     pr_merged = excluded.pr_merged,
                     issue_assigned = excluded.issue_assigned,
                     issue_comment = excluded.issue_comment,
                     issue_closed = excluded.issue_closed,
                     push = excluded.push,
                     ci_failed = excluded.ci_failed,
                     ci_succeeded = excluded.ci_succeeded,
                     digest_cadence = excluded.digest_cadence,
                     updated_at = excluded.updated_at"
            )
            .bind(actor.id)
            .bind(i64::from(preferences.pr_assigned))
            .bind(i64::from(preferences.pr_review_request))
            .bind(i64::from(preferences.pr_comment))
            .bind(i64::from(preferences.pr_merged))
            .bind(i64::from(preferences.issue_assigned))
            .bind(i64::from(preferences.issue_comment))
            .bind(i64::from(preferences.issue_closed))
            .bind(i64::from(preferences.push))
            .bind(i64::from(preferences.ci_failed))
            .bind(i64::from(preferences.ci_succeeded))
            .bind(cadence)
            .bind(now()),
            execute
        )
        .context("update notification preferences")?;
        tx.commit().await.context("commit notification preferences")
    }
}
