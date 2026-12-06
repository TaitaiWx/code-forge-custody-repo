use anyhow::Context;
use serde::Serialize;

use crate::{
    AccountCredential, AccountMutationRejected, Identity, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(Serialize, sqlx::FromRow)]
pub struct SavedReply {
    id: i64,
    title: String,
    body: String,
}

#[derive(Debug)]
pub enum SavedReplyError {
    Missing,
    Duplicate,
    Invalid,
    Account(AccountMutationRejected),
    Database(anyhow::Error),
}

impl From<anyhow::Error> for SavedReplyError {
    fn from(error: anyhow::Error) -> Self {
        if let Some(error) = error.downcast_ref::<AccountMutationRejected>() {
            return Self::Account(*error);
        }
        Self::Database(error)
    }
}

impl From<sqlx::Error> for SavedReplyError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

impl Store {
    pub async fn saved_replies(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<Vec<SavedReply>, SavedReplyError> {
        let mut tx = self
            .begin_account_preference_read(actor, credential)
            .await?;
        let replies =
            storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT id, title, body FROM saved_replies WHERE user_id = $1 ORDER BY title, id"
            ).bind(actor), fetch_all
        )
            .context("read saved replies")?;
        tx.commit().await?;
        Ok(replies)
    }

    pub async fn create_saved_reply(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
        title: &str,
        body: &str,
    ) -> Result<i64, SavedReplyError> {
        if title.is_empty() || body.is_empty() || title.contains('\0') || body.contains('\0') {
            return Err(SavedReplyError::Invalid);
        }
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO saved_replies (user_id, title, body, created_at)
                 VALUES ($1, $2, $3, $4) ON CONFLICT (user_id, title) DO NOTHING RETURNING id"
            )
            .bind(actor.id)
            .bind(title)
            .bind(body)
            .bind(now()),
            fetch_optional
        )
        .context("create saved reply")?
        .ok_or(SavedReplyError::Duplicate)?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn delete_saved_reply(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<(), SavedReplyError> {
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(
                "DELETE FROM saved_replies WHERE user_id = $1 AND id = $2 RETURNING id"
            )
            .bind(actor.id)
            .bind(id),
            fetch_optional
        )
        .context("delete saved reply")?
        .ok_or(SavedReplyError::Missing)?;
        tx.commit().await?;
        Ok(())
    }
}
