use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::{Postgres, SqlStr, Sqlite, SqlitePool, Transaction};

use crate::{
    AccountCredential, Identity, LoginContext, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    lfs_write::{UploadTransaction, storage_query},
    push_ci::ensure_dispatch_workspace,
    push_policy::admit_git_storage_in,
};

pub struct NewRepository<'a> {
    pub name: &'a str,
    pub namespace: &'a str,
    pub description: &'a str,
    pub private: Option<bool>,
    pub request: LoginContext<'a>,
}

#[derive(Debug)]
pub enum RepositoryCreationError {
    NameTaken,
    InvalidNamespace,
    OrganizationAccess,
    OrganizationCreationDisabled,
    OrganizationPrivateOnly,
    Unauthorized,
    Maintenance,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for RepositoryCreationError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

pub struct PendingRepository {
    pub(crate) transaction: UploadTransaction,
    pub(crate) repository: ReadableRepository,
}

impl PendingRepository {
    pub(crate) fn new(transaction: UploadTransaction, repository: ReadableRepository) -> Self {
        Self {
            transaction,
            repository,
        }
    }

    pub fn repository(&self) -> &ReadableRepository {
        &self.repository
    }

    pub async fn commit(self) -> Result<ReadableRepository> {
        self.transaction
            .commit()
            .await
            .context("commit repository creation")?;
        Ok(self.repository)
    }

    /// Charge staged Git bytes to the repository workspace in the creation transaction.
    pub async fn admit_git_storage(&mut self, bytes: i64) -> Result<bool> {
        admit_git_storage_in(&mut self.transaction, self.repository.id, bytes).await
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct Organization {
    pub(crate) id: i64,
    pub(crate) name: String,
    allows_creation: bool,
    permits_public: bool,
}

async fn begin_durable_sqlite_repository_transaction(
    pool: &SqlitePool,
) -> Result<Transaction<'static, Sqlite>> {
    let mut connection = pool.acquire().await?;
    // Close the connection even on cancellation so ordinary pool users keep
    // their configured synchronous mode.
    connection.close_on_drop();
    sqlx::query("PRAGMA main.synchronous = FULL")
        .execute(&mut *connection)
        .await
        .context("enable durable SQLite repository commit")?;
    Transaction::begin(connection, Some(SqlStr::from_static("BEGIN IMMEDIATE")))
        .await
        .context("begin durable SQLite repository transaction")
}

impl Store {
    /// Keep the row and its side effects uncommitted until the Git directory
    /// has been durably published.
    pub async fn begin_repository_creation(
        &self,
        actor_id: i64,
        credentials: AccountCredential<'_>,
        input: NewRepository<'_>,
        durable_id: bool,
    ) -> Result<PendingRepository, RepositoryCreationError> {
        let reserved_id = self.reserve_repository_id(durable_id).await?;
        let mut tx = self
            .begin_repository_transaction(durable_id)
            .await
            .context("begin repository creation")?;
        let (actor, default_private) =
            lock_repository_creator(&mut tx, actor_id, credentials).await?;

        let organization = if input.namespace.is_empty()
            || input.namespace.eq_ignore_ascii_case(&actor.username)
        {
            None
        } else {
            Some(authorize_organization(&mut tx, actor.id, input.namespace).await?)
        };
        let mut private = input.private.unwrap_or(default_private);
        if let Some(organization) = &organization
            && !organization.permits_public
        {
            if input.private == Some(false) {
                return Err(RepositoryCreationError::OrganizationPrivateOnly);
            }
            private = true;
        }
        let org_id = organization.as_ref().map(|organization| organization.id);
        let namespace = organization
            .map(|organization| organization.name)
            .unwrap_or_else(|| actor.username.clone());
        let at = Utc::now();
        let repo = reserve_repository(
            &mut tx,
            actor.id,
            RepositoryReservation {
                org_id,
                namespace,
                name: input.name,
                description: input.description,
                private,
                default_branch: "main",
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
            input.request,
            &at.to_rfc3339_opts(SecondsFormat::Nanos, true),
        )
        .await?;
        Ok(PendingRepository::new(tx, repo))
    }

    pub(crate) async fn begin_repository_transaction(
        &self,
        durable_id: bool,
    ) -> Result<UploadTransaction> {
        if let (true, Pool::Sqlite(pool)) = (durable_id, &self.pool) {
            self.require_write_access()?;
            return Ok(UploadTransaction::Sqlite(
                begin_durable_sqlite_repository_transaction(pool).await?,
            ));
        }
        let mut tx = self.begin_storage_transaction().await?;
        if durable_id && let UploadTransaction::Postgres(db) = &mut tx {
            sqlx::query("SET LOCAL synchronous_commit = on")
                .execute(&mut **db)
                .await
                .context("enable durable PostgreSQL repository commit")?;
        }
        Ok(tx)
    }

    /// Consume an ID before its Git path can outlive the repository transaction.
    pub(crate) async fn reserve_repository_id(&self, durable_id: bool) -> Result<Option<i64>> {
        if !durable_id {
            return Ok(None);
        }
        self.require_write_access()?;
        let id = match &self.pool {
            Pool::Sqlite(pool) => {
                let mut tx = begin_durable_sqlite_repository_transaction(pool).await?;
                let (sequence, largest_id): (i64, i64) = sqlx::query_as(
                    "SELECT COALESCE((SELECT MAX(seq) FROM sqlite_sequence WHERE name = 'repos'), 0),
                            COALESCE((SELECT MAX(id) FROM repos), 0)",
                )
                .fetch_one(&mut *tx)
                .await
                .context("read SQLite repository ID high-water mark")?;
                let id = sequence
                    .max(largest_id)
                    .max(0)
                    .checked_add(1)
                    .context("repository ID space exhausted")?;
                let updated =
                    sqlx::query("UPDATE sqlite_sequence SET seq = $1 WHERE name = 'repos'")
                        .bind(id)
                        .execute(&mut *tx)
                        .await
                        .context("advance SQLite repository ID high-water mark")?
                        .rows_affected();
                ensure!(updated <= 1, "duplicate SQLite repository sequence");
                if updated == 0 {
                    sqlx::query("INSERT INTO sqlite_sequence (name, seq) VALUES ('repos', $1)")
                        .bind(id)
                        .execute(&mut *tx)
                        .await
                        .context("initialize SQLite repository ID high-water mark")?;
                }
                tx.commit()
                    .await
                    .context("commit SQLite repository ID reservation")?;
                id
            }
            Pool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                // Commit before exposing the sequence value to the filesystem.
                sqlx::query("SET LOCAL synchronous_commit = on")
                    .execute(&mut *tx)
                    .await?;
                let id: i64 = sqlx::query_scalar(
                    "SELECT nextval(pg_get_serial_sequence('repos', 'id')::regclass)",
                )
                .fetch_one(&mut *tx)
                .await
                .context("advance PostgreSQL repository ID sequence")?;
                tx.commit()
                    .await
                    .context("commit PostgreSQL repository ID reservation")?;
                id
            }
        };
        ensure!(id > 0, "invalid reserved repository ID");
        Ok(Some(id))
    }
}

pub(crate) async fn lock_repository_creator(
    tx: &mut UploadTransaction,
    actor_id: i64,
    credentials: AccountCredential<'_>,
) -> Result<(Identity, bool), RepositoryCreationError> {
    // Account lifecycle and credential locks protect authorization. Keep the
    // user key stable without blocking membership changes that hold an org row.
    let lock = tx.locking_sql("", " FOR KEY SHARE OF u");
    let sql = format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND {ACTIVE_USER}{lock}");
    let actor: Identity = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(actor_id),
        fetch_optional
    )
    .context("lock repository creator")?
    .ok_or(RepositoryCreationError::Unauthorized)?;
    if !lock_account_credential(tx, actor.id, credentials).await? {
        return Err(RepositoryCreationError::Unauthorized);
    }
    let (default_private, maintenance): (bool, bool) = storage_query!(
        tx,
        sqlx::query_as(
            "SELECT default_repo_private <> 0, maintenance <> 0 FROM site_settings WHERE id = 1"
        ),
        fetch_optional
    )
    .context("read repository creation policy")?
    .unwrap_or((true, false));
    if maintenance && !actor.is_admin {
        return Err(RepositoryCreationError::Maintenance);
    }
    Ok((actor, default_private))
}

pub(crate) struct RepositoryReservation<'a> {
    pub org_id: Option<i64>,
    pub namespace: String,
    pub name: &'a str,
    pub description: &'a str,
    pub private: bool,
    pub default_branch: &'a str,
    pub parent_id: Option<i64>,
}

/// Recovery must wait for the publisher's transaction even after its client disconnects.
pub(crate) async fn lock_repository_publication(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(
            hashtextextended('forged-repository-publication:' || CAST($1 AS text), 0)
         )",
    )
    .bind(id.to_string())
    .execute(&mut **tx)
    .await
    .context("lock PostgreSQL repository publication")?;
    Ok(())
}

pub(crate) async fn reserve_repository(
    tx: &mut UploadTransaction,
    actor_id: i64,
    entry: RepositoryReservation<'_>,
    at: DateTime<Utc>,
    reserved_id: Option<i64>,
) -> Result<ReadableRepository, RepositoryCreationError> {
    if let (Some(id), UploadTransaction::Postgres(db)) = (reserved_id, &mut *tx) {
        lock_repository_publication(db, id).await?;
    }
    let timestamp = at.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let (id_column, id_value) = if reserved_id.is_some() {
        (", id", ", $9")
    } else {
        ("", "")
    };
    let sql = format!(
        "INSERT INTO repos (owner_id, org_id, name, description, is_private, default_branch,
                            parent_id, created_at, updated_at{id_column})
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8{id_value})
         ON CONFLICT DO NOTHING RETURNING id,
             ($2 IS NULL
              OR EXISTS (SELECT 1 FROM users WHERE id = $1 AND is_admin <> 0)
              OR EXISTS (SELECT 1 FROM org_members WHERE org_id = $2 AND user_id = $1
                         AND role IN ('owner', 'admin'))) AS can_admin"
    );
    let (id, can_admin): (i64, bool) = storage_query!(
        &mut *tx,
        {
            let query = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(actor_id)
                .bind(entry.org_id)
                .bind(entry.name)
                .bind(entry.description)
                .bind(i64::from(entry.private))
                .bind(entry.default_branch)
                .bind(entry.parent_id)
                .bind(&timestamp);
            if let Some(id) = reserved_id {
                query.bind(id)
            } else {
                query
            }
        },
        fetch_optional
    )
    .context("reserve repository name")?
    .ok_or(RepositoryCreationError::NameTaken)?;
    ensure_dispatch_workspace(tx, id).await?;
    Ok(ReadableRepository {
        id,
        namespace: entry.namespace,
        org_id: entry.org_id,
        name: entry.name.into(),
        description: entry.description.into(),
        is_private: entry.private,
        is_archived: false,
        wiki_enabled: true,
        parent_id: entry.parent_id,
        default_branch: entry.default_branch.into(),
        updated_at: at.to_rfc3339_opts(SecondsFormat::Secs, true),
        can_write: true,
        can_admin,
    })
}

pub(crate) async fn authorize_organization(
    tx: &mut UploadTransaction,
    actor_id: i64,
    name: &str,
) -> Result<Organization, RepositoryCreationError> {
    let sql = tx.locking_sql(
        "SELECT id, name, allow_repo_creation <> 0 AS allows_creation,
            allow_public_repos <> 0 AS permits_public FROM orgs WHERE name = $1",
        "SELECT id, CAST(name AS TEXT) AS name, allow_repo_creation <> 0 AS allows_creation,
            allow_public_repos <> 0 AS permits_public FROM orgs WHERE name = CAST($1 AS citext) FOR SHARE",
    );
    let organization: Organization =
        storage_query!(&mut *tx, sqlx::query_as(sql).bind(name), fetch_optional)
            .context("lock organization repository policy")?
            .ok_or(RepositoryCreationError::InvalidNamespace)?;
    let sql = tx.locking_sql(
        "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2",
        "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2 FOR SHARE",
    );
    let role: Option<String> = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sql).bind(organization.id).bind(actor_id),
        fetch_optional
    )
    .context("verify organization repository creator")?;
    check_organization_creator(role.as_deref(), organization.allows_creation)?;
    Ok(organization)
}

pub(crate) fn check_organization_creator(
    role: Option<&str>,
    allows_creation: bool,
) -> Result<(), RepositoryCreationError> {
    match role {
        Some("owner" | "admin") => Ok(()),
        Some("member") if allows_creation => Ok(()),
        Some("member") => Err(RepositoryCreationError::OrganizationCreationDisabled),
        _ => Err(RepositoryCreationError::OrganizationAccess),
    }
}

pub(crate) async fn record_creation(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    actor: &Identity,
    request: LoginContext<'_>,
    timestamp: &str,
) -> Result<()> {
    let name = format!("{}/{}", repo.namespace, repo.name);
    let payload = serde_json::json!({ "name": repo.name, "owner": repo.namespace }).to_string();
    storage_query!(
        &mut *tx,
        sqlx::query(
            "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
                     VALUES ($1, $2, 'repo.created', $3, $4)"
        )
        .bind(repo.id)
        .bind(actor.id)
        .bind(payload)
        .bind(timestamp),
        execute
    )
    .context("record repository creation activity")?;
    let detail = serde_json::json!({ "private": repo.is_private }).to_string();
    storage_query!(
        &mut *tx,
        sqlx::query("INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
                     VALUES ($1, $2, $3, 'repo.create', 'repo', $4, $5, $6, $7, $8)")
            .bind(timestamp).bind(actor.id).bind(&actor.username).bind(repo.id).bind(&name)
            .bind(request.ip).bind(request.user_agent).bind(detail), execute
    ).context("record repository creation audit")?;
    Ok(())
}
