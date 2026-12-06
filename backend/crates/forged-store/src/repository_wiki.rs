use anyhow::{Context, Result};

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

// Some databases predate the reservation of the .wiki suffix. Check deleted
// repositories too because their on-disk directories can still be restored.
fn wiki_path_claim(postgres: bool) -> String {
    let collation = if postgres { " COLLATE \"C\"" } else { "" };
    format!("SELECT EXISTS (
        SELECT 1 FROM repos r JOIN users u ON u.id = r.owner_id
        LEFT JOIN orgs o ON o.id = r.org_id
        WHERE LOWER(CAST(COALESCE(o.name, u.username) AS TEXT){collation}) = LOWER(CAST($1 AS TEXT){collation})
          AND LOWER(r.name{collation}) = LOWER(CAST($2 AS TEXT){collation})
    )")
}

#[derive(Debug)]
pub enum WikiWriteError {
    Repository(PipelineControlError),
    CredentialChanged,
    Disabled,
    PathClaimed,
}

impl From<PipelineControlError> for WikiWriteError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for WikiWriteError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}

pub struct WikiWriteReservation(UploadTransaction);

impl Store {
    pub async fn wiki_path_claimed(&self, namespace: &str, name: &str) -> Result<bool> {
        let slug = format!("{name}.wiki");
        let sql = wiki_path_claim(matches!(&self.pool, Pool::Postgres(_)));
        macro_rules! find {
            ($pool:ident) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(namespace)
                    .bind(&slug)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => find!(pool),
            Pool::Postgres(pool) => find!(pool),
        }
        .context("check wiki sidecar path")
    }

    pub async fn reserve_wiki_write(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<WikiWriteReservation, WikiWriteError> {
        let (mut tx, _) = self.begin_pipeline_control(repository, actor).await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(WikiWriteError::CredentialChanged);
        }
        let enabled: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT wiki_enabled <> 0 FROM repos WHERE id = $1")
                .bind(repository.id),
            fetch_one
        )
        .context("check wiki setting")?;
        if !enabled {
            return Err(WikiWriteError::Disabled);
        }
        if wiki_path_claimed_in(&mut tx, &repository.namespace, &repository.name).await? {
            return Err(WikiWriteError::PathClaimed);
        }
        Ok(WikiWriteReservation(tx))
    }
}

pub(crate) async fn wiki_path_claimed_in(
    tx: &mut UploadTransaction,
    namespace: &str,
    name: &str,
) -> Result<bool> {
    let slug = format!("{name}.wiki");
    let sql = wiki_path_claim(matches!(tx, UploadTransaction::Postgres(_)));
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(namespace)
            .bind(&slug),
        fetch_one
    )
    .context("check wiki sidecar path")
}

impl WikiWriteReservation {
    pub async fn finish(
        mut self,
        repository_id: i64,
        actor_id: i64,
        page_update: Option<(&str, &str)>,
    ) -> Result<()> {
        if let Some((page, sha)) = page_update {
            let payload = serde_json::json!({ "page": page, "sha": sha }).to_string();
            storage_query!(
                &mut self.0,
                sqlx::query(
                    "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
                     VALUES ($1, $2, 'wiki.updated', $3, $4)"
                )
                .bind(repository_id)
                .bind(actor_id)
                .bind(payload)
                .bind(now()),
                execute
            )
            .context("record wiki update activity")?;
        }
        self.0.commit().await.context("finish wiki write")
    }
}
