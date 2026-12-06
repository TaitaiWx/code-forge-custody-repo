use std::collections::HashSet;

use anyhow::Context;

use crate::{
    AccountCredential, Identity, RepositoryCreationError, Store,
    authentication::ACTIVE_USER,
    lfs_write::{UploadTransaction, storage_query},
    repository_creation::{authorize_organization, lock_repository_creator},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportDestination {
    pub namespace: String,
    pub(super) kind: DestinationKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DestinationKind {
    Personal(i64),
    Organization(i64),
}

impl ImportDestination {
    pub(super) fn ids(&self, actor: i64) -> (i64, Option<i64>) {
        match self.kind {
            DestinationKind::Personal(owner) => (owner, None),
            DestinationKind::Organization(org) => (actor, Some(org)),
        }
    }

    pub(super) fn scope(&self) -> String {
        match self.kind {
            DestinationKind::Personal(id) => format!("user:{id}"),
            DestinationKind::Organization(id) => format!("org:{id}"),
        }
    }

    pub(super) async fn lock_delegated_accounts(
        &self,
        tx: &mut UploadTransaction,
        actor: i64,
    ) -> Result<(), RepositoryCreationError> {
        if let DestinationKind::Personal(owner) = self.kind
            && owner != actor
        {
            let sql = tx.locking_sql(
                "SELECT id FROM users WHERE id IN ($1, $2) ORDER BY id",
                "SELECT id FROM users WHERE id IN ($1, $2) ORDER BY id FOR UPDATE",
            );
            let _: Vec<i64> = storage_query!(
                tx,
                sqlx::query_scalar(sql).bind(actor).bind(owner),
                fetch_all
            )
            .context("lock the importing administrator and destination account")?;
        }
        Ok(())
    }

    pub(super) async fn lock_organization_quota(
        &self,
        tx: &mut UploadTransaction,
    ) -> Result<(), RepositoryCreationError> {
        if let DestinationKind::Organization(org) = self.kind {
            let sql = tx.locking_sql(
                "SELECT id FROM orgs WHERE id = (SELECT owner_id FROM namespace_workspaces WHERE kind = 'organization' AND namespace_id = $1) AND parent_id IS NULL",
                "SELECT id FROM orgs WHERE id = (SELECT owner_id FROM namespace_workspaces WHERE kind = 'organization' AND namespace_id = $1) AND parent_id IS NULL FOR UPDATE",
            );
            let _: i64 = storage_query!(tx, sqlx::query_scalar(sql).bind(org), fetch_one)
                .context("lock the import destination's organization quota")?;
        }
        Ok(())
    }

    pub(super) async fn resolve(
        tx: &mut UploadTransaction,
        actor: &Identity,
        namespace: &str,
    ) -> Result<Self, RepositoryCreationError> {
        if namespace.is_empty() || namespace.eq_ignore_ascii_case(&actor.username) {
            return Ok(Self {
                namespace: actor.username.clone(),
                kind: DestinationKind::Personal(actor.id),
            });
        }
        match authorize_organization(tx, actor.id, namespace).await {
            Ok(org) => Ok(Self {
                namespace: org.name,
                kind: DestinationKind::Organization(org.id),
            }),
            Err(RepositoryCreationError::InvalidNamespace) if actor.is_admin => {
                let name = tx.locking_sql("$1 COLLATE NOCASE", "CAST($1 AS citext)");
                let sql = format!(
                    "SELECT id, CAST(username AS TEXT) FROM users u WHERE username = {name} AND {ACTIVE_USER}"
                );
                let (id, username): (i64, String) = storage_query!(
                    tx,
                    sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(namespace),
                    fetch_optional
                )
                .context("resolve delegated import destination")?
                .ok_or(RepositoryCreationError::InvalidNamespace)?;
                Ok(Self {
                    namespace: username,
                    kind: DestinationKind::Personal(id),
                })
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn ensure_current(
        &self,
        tx: &mut UploadTransaction,
        actor: &Identity,
    ) -> Result<(), RepositoryCreationError> {
        if &Self::resolve(tx, actor, &self.namespace).await? != self {
            return Err(RepositoryCreationError::InvalidNamespace);
        }
        Ok(())
    }

    pub(super) async fn existing(
        &self,
        tx: &mut UploadTransaction,
    ) -> Result<HashSet<String>, RepositoryCreationError> {
        let (scope, id) = match self.kind {
            DestinationKind::Personal(id) => ("owner_id = $1 AND org_id IS NULL", id),
            DestinationKind::Organization(id) => ("org_id = $1", id),
        };
        // Repository names remain reserved while a soft-deleted repo is in the trash.
        let sql = format!("SELECT name FROM repos WHERE {scope}");
        let names: Vec<String> = storage_query!(
            tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id),
            fetch_all
        )
        .context("check repository import destination names")?;
        Ok(names
            .into_iter()
            .map(|name| name.to_ascii_lowercase())
            .collect())
    }
}

pub struct ImportPreview {
    pub destination: ImportDestination,
    pub existing: HashSet<String>,
    pub in_progress: HashSet<String>,
}

impl Store {
    pub async fn preview_repository_imports(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        namespace: &str,
    ) -> Result<ImportPreview, RepositoryCreationError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("inspect repository import destination")?;
        let (actor, _) = lock_repository_creator(&mut tx, actor_id, credential).await?;
        let destination = ImportDestination::resolve(&mut tx, &actor, namespace).await?;
        let existing = destination.existing(&mut tx).await?;
        let in_progress: Vec<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT destination_name FROM imports
                 WHERE destination_scope = $1 AND status IN ('pending', 'running')"
            )
            .bind(destination.scope()),
            fetch_all
        )
        .context("check active repository imports")?;
        tx.commit()
            .await
            .context("finish import destination inspection")?;
        Ok(ImportPreview {
            destination,
            existing,
            in_progress: in_progress.into_iter().collect(),
        })
    }
}
