use std::fmt;

use crate::{
    AccountCredential, Identity, Pool, Store, VerifiedPassword,
    account_credentials::{lock_account_credential, read_account_credential},
    authentication::ACTIVE_USER,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    trash_purge::expired,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};

#[derive(Clone, Copy)]
pub enum AccountChange {
    Disable,
    Enable,
    Retire,
}

#[derive(Clone, Copy, Debug)]
pub enum AccountMutationRejected {
    Inactive,
    InvalidPassword,
    LastAdministrator,
    Maintenance,
}

impl fmt::Display for AccountMutationRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Inactive => "user not found",
            Self::InvalidPassword => "password incorrect",
            Self::LastAdministrator => "cannot remove the last active site administrator",
            Self::Maintenance => "Forge is in maintenance mode",
        })
    }
}

impl std::error::Error for AccountMutationRejected {}

const ACCOUNT_LOCK: &str = "UPDATE site_settings SET id = id WHERE id = 1";
const ACCOUNT_STATE: &str = "SELECT is_admin <> 0, deleted_at FROM users
    WHERE id = $1 AND retired_at = ''
      AND (CAST($2 AS TEXT) IS NULL OR (deleted_at = '' AND password_hash = $2))";
pub(crate) const MAINTENANCE: &str =
    "SELECT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)";
pub(crate) const ANOTHER_ADMIN: &str = "SELECT EXISTS (SELECT 1 FROM users WHERE id <> $1 AND is_admin <> 0 AND deleted_at = '' AND retired_at = '')";
const CREDENTIALS: &[&str] = &[
    "sessions",
    "tokens",
    "registry_tokens",
    "password_resets",
    "email_verifications",
    "auth_challenges",
];
const RETIRED_CREDENTIALS_AND_LINKS: &[&str] = &[
    "ssh_keys",
    "identities",
    "sso_subject_owners",
    "totp_recovery_codes",
    "user_passkeys",
    "passkey_user_handles",
    "notif_prefs",
    "org_members",
    "repo_collaborators",
];
const RETIRE: &str = "UPDATE users
    SET retired_at = $1, deleted_at = CASE WHEN deleted_at = '' THEN $1 ELSE deleted_at END,
        email = $2, password_hash = '', is_admin = 0, auth_source = 'local',
        totp_secret = '', totp_enabled = 0, quota_bytes = 0,
        last_login_at = NULL, email_verified_at = NULL, updated_at = $1
    WHERE id = $3";

impl Store {
    pub(crate) async fn begin_account_preference_read(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let active: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND deleted_at = '' AND retired_at = '')"
            ).bind(actor),
            fetch_one
        )?;
        if !active || !read_account_credential(&mut tx, actor, credential).await? {
            return Err(AccountMutationRejected::Inactive.into());
        }
        Ok(tx)
    }

    pub(crate) async fn begin_account_preference_change(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction> {
        let mut tx = self.begin_storage_transaction().await?;
        let lock = tx.locking_sql("", " FOR KEY SHARE OF u");
        let sql = format!(
            "SELECT CAST(u.username AS TEXT), u.is_admin <> 0
             FROM users u WHERE u.id = $1 AND u.id > 0 AND {ACTIVE_USER}{lock}"
        );
        let active: Option<(String, bool)> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(actor.id),
            fetch_optional
        )
        .context("revalidate account for preferences")?;
        let (username, admin) = active.ok_or(AccountMutationRejected::Inactive)?;
        ensure!(
            username == actor.username
                && lock_account_credential(&mut tx, actor.id, credential).await?,
            AccountMutationRejected::Inactive
        );
        if !admin {
            let maintenance: bool =
                storage_query!(&mut tx, sqlx::query_scalar(MAINTENANCE), fetch_one)?;
            ensure!(!maintenance, AccountMutationRejected::Maintenance);
        }
        Ok(tx)
    }

    pub async fn account_id(&self, username: &str) -> Result<i64> {
        let id = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar("SELECT id FROM users WHERE username = $1")
                    .bind(username)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar("SELECT id FROM users WHERE username = CAST($1 AS citext)")
                    .bind(username)
                    .fetch_optional(pool)
                    .await?
            }
        };
        id.context("user not found")
    }

    pub async fn change_account_from_cli(&self, id: i64, change: AccountChange) -> Result<()> {
        let mut tx = self.begin_account_lifecycle_change().await?;
        if matches!(change, AccountChange::Enable) {
            let deleted_at = account_deletion_timestamp(&mut tx, id)
                .await?
                .ok_or(AccountMutationRejected::Inactive)?;
            ensure!(!deleted_at.is_empty(), "user is not disabled");
            enable_trashed_account(&mut tx, id, &deleted_at).await?;
        } else if !change_account_in(&mut tx, id, change, None, None).await? {
            return Ok(());
        }
        let action = match change {
            AccountChange::Disable => "user.disable",
            AccountChange::Enable => "user.enable",
            AccountChange::Retire => "user.delete",
        };
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO audit_events (ts, action, target_type, target_id, target_name, detail)
                SELECT $1, $2, 'user', id, CAST(username AS TEXT), $3 FROM users WHERE id = $4"
            )
            .bind(now())
            .bind(action)
            .bind(r#"{"source":"cli"}"#)
            .bind(id),
            execute
        )
        .context("audit CLI account administration")?;
        tx.commit().await.context("commit CLI account change")
    }

    pub async fn retire_own_account(
        &self,
        id: i64,
        VerifiedPassword(checked): VerifiedPassword,
    ) -> Result<()> {
        ensure!(checked.id == id, AccountMutationRejected::InvalidPassword);
        self.change_account_with_password(
            id,
            AccountChange::Retire,
            Some(&checked.password_hash),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn retire_expired_account(&self, id: i64, cutoff: DateTime<Utc>) -> Result<bool> {
        self.change_account_with_password(id, AccountChange::Retire, None, Some(cutoff))
            .await
    }

    async fn change_account_with_password(
        &self,
        id: i64,
        change: AccountChange,
        checked_password: Option<&str>,
        expiry_cutoff: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        let mut tx = self.begin_account_lifecycle_change().await?;
        let changed =
            change_account_in(&mut tx, id, change, checked_password, expiry_cutoff).await?;
        if changed {
            tx.commit().await?;
        }
        Ok(changed)
    }

    pub(crate) async fn begin_account_lifecycle_change(&self) -> Result<UploadTransaction> {
        self.require_write_access()?;
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
            }
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                    .await?,
            ),
        };
        // Keep the site lock shared with Go account lifecycle operations and
        // acquire it before touching credentials or personal repositories.
        storage_query!(&mut tx, sqlx::query(ACCOUNT_LOCK), execute)?;
        Ok(tx)
    }
}

pub(crate) async fn change_account_in(
    tx: &mut UploadTransaction,
    id: i64,
    change: AccountChange,
    checked_password: Option<&str>,
    expiry_cutoff: Option<DateTime<Utc>>,
) -> Result<bool> {
    let lock = tx.locking_sql("", " FOR UPDATE");
    let sql = format!("{ACCOUNT_STATE}{lock}");
    let current: Option<(bool, String)> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(checked_password),
        fetch_optional
    )?;
    let Some((admin, deleted_at)) = current else {
        if expiry_cutoff.is_some() {
            return Ok(false);
        }
        return Err(if checked_password.is_some() {
            AccountMutationRejected::InvalidPassword
        } else {
            AccountMutationRejected::Inactive
        }
        .into());
    };
    if expiry_cutoff.is_some_and(|cutoff| !expired(&deleted_at, cutoff)) {
        return Ok(false);
    }
    if checked_password.is_some() && !admin {
        let maintenance: bool =
            storage_query!(&mut *tx, sqlx::query_scalar(MAINTENANCE), fetch_one)?;
        ensure!(!maintenance, AccountMutationRejected::Maintenance);
    }
    if admin && deleted_at.is_empty() {
        let another: bool = storage_query!(
            &mut *tx,
            sqlx::query_scalar(ANOTHER_ADMIN).bind(id),
            fetch_one
        )?;
        ensure!(another, AccountMutationRejected::LastAdministrator);
    }
    let at = now();
    let retire = matches!(change, AccountChange::Retire);
    if retire {
        storage_query!(
            &mut *tx,
            sqlx::query(RETIRE)
                .bind(&at)
                .bind(retired_email()?)
                .bind(id),
            execute
        )?;
    } else if deleted_at.is_empty() {
        storage_query!(
            &mut *tx,
            sqlx::query("UPDATE users SET deleted_at = $1 WHERE id = $2")
                .bind(&at)
                .bind(id),
            execute
        )?;
    } else {
        return Ok(false);
    }
    let retired_tables = if retire {
        RETIRED_CREDENTIALS_AND_LINKS
    } else {
        &[]
    };
    for table in CREDENTIALS.iter().chain(retired_tables) {
        storage_query!(
            &mut *tx,
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE user_id = $1"
            )))
            .bind(id),
            execute
        )?;
    }
    for statement in [
        "UPDATE repos SET deleted_at = $1 WHERE owner_id = $2 AND org_id IS NULL AND deleted_at = ''",
        "UPDATE packages SET deleted_at = $1 WHERE owner_id = $2 AND deleted_at = ''",
    ] {
        storage_query!(&mut *tx, sqlx::query(statement).bind(&at).bind(id), execute)?;
    }
    if retire {
        storage_query!(
            &mut *tx,
            sqlx::query(
                "DELETE FROM repo_push_mirrors WHERE repo_id IN
                         (SELECT id FROM repos WHERE owner_id = $1 AND org_id IS NULL)"
            )
            .bind(id),
            execute
        )?;
    }
    Ok(true)
}

pub(crate) async fn account_deletion_timestamp(
    tx: &mut UploadTransaction,
    id: i64,
) -> Result<Option<String>> {
    storage_query!(
        tx,
        sqlx::query_scalar("SELECT deleted_at FROM users WHERE id = $1 AND retired_at = ''")
            .bind(id),
        fetch_optional
    )
    .context("read account deletion timestamp")
}

pub(crate) async fn enable_trashed_account(
    tx: &mut UploadTransaction,
    id: i64,
    deleted_at: &str,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query("UPDATE users SET deleted_at = '' WHERE id = $1").bind(id),
        execute
    )?;
    for statement in [
        "UPDATE repos SET deleted_at = '' WHERE owner_id = $1 AND org_id IS NULL AND deleted_at = $2",
        "UPDATE packages SET deleted_at = '' WHERE owner_id = $1 AND deleted_at = $2",
    ] {
        storage_query!(
            tx,
            sqlx::query(statement).bind(id).bind(deleted_at),
            execute
        )?;
    }
    Ok(())
}

fn retired_email() -> Result<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random)
        .map_err(|error| anyhow::anyhow!("generate retired account ID: {error}"))?;
    Ok(format!("retired:{}", hex::encode(random)))
}
