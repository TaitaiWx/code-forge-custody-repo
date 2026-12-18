use crate::{
    Pool, Store,
    lfs_write::{UploadTransaction, storage_query},
    repository_creation::lock_repository_publication,
};
use anyhow::{Context, Result, ensure};
use argon2::password_hash::{PasswordHasher, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use jiff::Timestamp;
use serde::Serialize;

#[derive(Serialize, sqlx::FromRow)]
pub struct Repository {
    pub id: i64,
    pub namespace: String,
    pub name: String,
    pub is_private: bool,
    pub is_archived: bool,
    pub default_branch: String,
    pub updated_at: String,
    pub workspace_id: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub email: String,
    pub is_admin: bool,
    pub created_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct AuditEvent {
    pub id: i64,
    pub ts: String,
    pub actor_name: String,
    pub action: String,
    pub target_type: String,
    pub target_id: i64,
    pub ip: String,
    pub detail: String,
}

const REPO_SELECT: &str = "SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
    r.name, (r.is_private <> 0) AS is_private, (r.is_archived <> 0) AS is_archived,
    r.default_branch, r.updated_at, w.workspace_id
    FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
    LEFT JOIN repository_workspaces w ON w.repo_id = r.id
    WHERE r.deleted_at = ''";
const USER_SELECT: &str = "SELECT id, CAST(username AS TEXT) AS username,
    CAST(email AS TEXT) AS email, (is_admin <> 0) AS is_admin, created_at
    FROM users WHERE deleted_at = '' ORDER BY id";
pub(crate) const INSERT_USER: &str = "INSERT INTO users
    (username, email, password_hash, is_admin, created_at, updated_at)
    VALUES ($1, $2, $3, $4, $5, $5) RETURNING id";
pub(crate) const SETUP_OCCUPIED: &str = "SELECT EXISTS (SELECT 1 FROM users)";

pub(crate) fn account_namespace_conflict(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| db.is_unique_violation() || db.message() == "namespace already in use")
}

const CHANGE_PASSWORD: &str = "UPDATE users SET password_hash = $1, updated_at = $2
    WHERE retired_at = '' AND username = ";
const REVOKE_SESSIONS: &str = "DELETE FROM sessions WHERE user_id = $1";

// Both drivers support numbered bindings. Make the driver choice before type
// inference so query bindings and row decoding remain native to each driver.
macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}
pub(crate) use for_pool;

impl Store {
    pub async fn repositories(&self) -> Result<Vec<Repository>> {
        let sql = format!("{REPO_SELECT} ORDER BY r.updated_at DESC, r.id DESC");
        let repositories = for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(pool)
            .await)?;
        Ok(repositories)
    }

    pub async fn repositories_after(&self, id: i64, limit: i64) -> Result<Vec<Repository>> {
        let sql = format!("{REPO_SELECT} AND r.id > $1 ORDER BY r.id LIMIT $2");
        let repositories = for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(limit)
            .fetch_all(pool)
            .await)?;
        Ok(repositories)
    }

    pub async fn repository(&self, id: i64) -> Result<Repository> {
        self.repository_by_id(id)
            .await?
            .with_context(|| format!("active repository {id} not found"))
    }

    pub async fn repository_by_id(&self, id: i64) -> Result<Option<Repository>> {
        let sql = format!("{REPO_SELECT} AND r.id = $1");
        Ok(for_pool!(self, |pool| sqlx::query_as(
            sqlx::AssertSqlSafe(sql)
        )
        .bind(id)
        .fetch_optional(pool)
        .await)?)
    }

    /// Wait for in-flight publication, including an unacknowledged commit, and check all rows.
    pub async fn repository_row_exists(&self, id: i64) -> Result<bool> {
        self.require_write_access()?;
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(
                pool.begin_with("BEGIN IMMEDIATE")
                    .await
                    .context("wait for SQLite repository publication writer")?,
            ),
            Pool::Postgres(pool) => {
                let mut tx = pool
                    .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                    .await
                    .context("begin PostgreSQL repository publication check")?;
                lock_repository_publication(&mut tx, id).await?;
                UploadTransaction::Postgres(tx)
            }
        };
        // PostgreSQL takes a fresh snapshot here, after the lock statement returns.
        let exists = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM repos WHERE id = $1)").bind(id),
            fetch_one
        )
        .context("check repository row existence")?;
        tx.commit()
            .await
            .context("finish repository publication check")?;
        Ok(exists)
    }

    pub async fn repository_named(&self, namespace: &str, name: &str) -> Result<Repository> {
        let condition = match &self.pool {
            Pool::Sqlite(_) => {
                "COALESCE(o.name, u.username) = $1 COLLATE NOCASE
                AND LOWER(r.name) = LOWER($2)"
            }
            Pool::Postgres(_) => {
                "COALESCE(o.name, u.username) = CAST($1 AS citext)
                AND LOWER(r.name COLLATE \"C\") = LOWER($2 COLLATE \"C\")"
            }
        };
        let sql = format!("{REPO_SELECT} AND {condition}");
        let mut repositories: Vec<Repository> =
            for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(namespace)
                .bind(name)
                .fetch_all(pool)
                .await)?;
        ensure!(repositories.len() <= 1, "ambiguous repository namespace");
        repositories.pop().context("repository not found")
    }

    pub async fn set_archived(&self, repository: &Repository, archived: bool) -> Result<()> {
        self.require_write_access()?;
        let sql = "UPDATE repos SET is_archived = $1, updated_at = $2
            WHERE id = $3 AND deleted_at = '' AND name = $4 AND $5 =
            (SELECT CAST(COALESCE(o.name, u.username) AS TEXT)
             FROM users u LEFT JOIN orgs o ON o.id = repos.org_id WHERE u.id = repos.owner_id)
            RETURNING id";
        let id: Option<i64> = for_pool!(self, |pool| sqlx::query_scalar(sql)
            .bind(i64::from(archived))
            .bind(now())
            .bind(repository.id)
            .bind(&repository.name)
            .bind(&repository.namespace)
            .fetch_optional(pool)
            .await)?;
        ensure!(id.is_some(), "repository location changed");
        Ok(())
    }

    pub async fn users(&self) -> Result<Vec<User>> {
        Ok(for_pool!(self, |pool| sqlx::query_as(USER_SELECT)
            .fetch_all(pool)
            .await)?)
    }

    pub async fn set_quota(&self, username: &str, bytes: i64) -> Result<String> {
        self.require_write_access()?;
        ensure!(bytes >= 0, "quota must be nonnegative");
        let user_arg = match &self.pool {
            Pool::Sqlite(_) => "$2",
            Pool::Postgres(_) => "CAST($2 AS citext)",
        };
        let sql = format!(
            "UPDATE users SET quota_bytes = $1 WHERE username = {user_arg}
             RETURNING CAST(username AS TEXT)"
        );
        for_pool!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(bytes)
            .bind(username)
            .fetch_optional(pool)
            .await)?
        .context("user not found")
    }

    pub async fn needs_setup(&self) -> Result<bool> {
        let occupied: bool = for_pool!(self, |pool| sqlx::query_scalar(SETUP_OCCUPIED)
            .fetch_one(pool)
            .await)?;
        Ok(!occupied)
    }

    pub async fn create_user(
        &self,
        username: &str,
        email: &str,
        password: &str,
        admin: bool,
        initial: bool,
    ) -> Result<i64> {
        self.require_write_access()?;
        ensure!(
            !username.is_empty() && !email.is_empty() && password.len() >= 8,
            "username, email and a password of at least 8 characters are required"
        );
        let hash = hash_password(password)?;
        let timestamp = now();
        let admin = i64::from(admin || initial);
        macro_rules! insert {
            ($transaction:ident) => {
                sqlx::query_scalar(INSERT_USER)
                    .bind(username)
                    .bind(email)
                    .bind(&hash)
                    .bind(admin)
                    .bind(&timestamp)
                    .fetch_one(&mut *$transaction)
                    .await
                    .context("insert user")?
            };
        }
        let id = match &self.pool {
            Pool::Sqlite(pool) => {
                let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
                if initial {
                    let occupied: bool = sqlx::query_scalar(SETUP_OCCUPIED)
                        .fetch_one(&mut *transaction)
                        .await?;
                    ensure!(!occupied, "setup already complete");
                }
                let id = insert!(transaction);
                transaction.commit().await?;
                id
            }
            Pool::Postgres(pool) => {
                let mut transaction = pool.begin().await?;
                if initial {
                    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
                        .execute(&mut *transaction)
                        .await?;
                    let occupied: bool = sqlx::query_scalar(SETUP_OCCUPIED)
                        .fetch_one(&mut *transaction)
                        .await?;
                    ensure!(!occupied, "setup already complete");
                }
                let id = insert!(transaction);
                transaction.commit().await?;
                id
            }
        };
        Ok(id)
    }

    pub async fn set_password(&self, username: &str, password: &str) -> Result<()> {
        self.require_write_access()?;
        ensure!(
            password.len() >= 8,
            "password must be at least 8 characters"
        );
        let hash = hash_password(password)?;
        let timestamp = now();
        macro_rules! change {
            ($transaction:ident, $username_arg:literal) => {{
                let sql = format!("{CHANGE_PASSWORD} {} RETURNING id", $username_arg);
                let id: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(&hash)
                    .bind(&timestamp)
                    .bind(username)
                    .fetch_optional(&mut *$transaction)
                    .await?
                    .context("user not found")?;
                sqlx::query(REVOKE_SESSIONS)
                    .bind(id)
                    .execute(&mut *$transaction)
                    .await?;
                $transaction.commit().await?;
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => {
                let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
                change!(transaction, "$3");
            }
            Pool::Postgres(pool) => {
                let mut transaction = pool.begin().await?;
                change!(transaction, "CAST($3 AS citext)");
            }
        }
        Ok(())
    }
}

pub(crate) fn now() -> String {
    format!("{:.9}", Timestamp::now())
}

pub(crate) fn hash_password(password: &str) -> Result<String> {
    let mut salt = [0; 16];
    getrandom::fill(&mut salt).map_err(|error| anyhow::anyhow!("random salt: {error}"))?;
    let salt = SaltString::encode_b64(&salt)
        .map_err(|error| anyhow::anyhow!("encode password salt: {error}"))?;
    let params =
        Params::new(64 * 1024, 2, 1, Some(32)).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| anyhow::anyhow!("hash password: {error}"))?
        .to_string())
}
