mod listing;

pub use listing::{AdminActivityItem, AdminDirectoryUser, AdminPage};

use anyhow::Context;
use serde_json::{Value, json};

use crate::{
    AccountChange, AccountCredential, AccountMutationRejected, BrowserPasswordHash, LoginContext,
    StorageAdminError, Store,
    accounts::{ANOTHER_ADMIN, change_account_in},
    catalog::{INSERT_USER, account_namespace_conflict, now},
    lfs_write::{UploadTransaction, storage_query},
    site_settings::lock_site_admin,
    totp_settings::{delete_recovery_codes, delete_totp_login_challenges},
};

#[derive(Debug)]
pub enum AdminAccountError {
    Forbidden,
    Missing,
    Inactive,
    Taken,
    Invalid,
    LastAdministrator,
    TargetChanged,
    Database(anyhow::Error),
}

impl From<anyhow::Error> for AdminAccountError {
    fn from(error: anyhow::Error) -> Self {
        match error.downcast_ref::<AccountMutationRejected>() {
            Some(AccountMutationRejected::LastAdministrator) => Self::LastAdministrator,
            Some(AccountMutationRejected::Inactive) => Self::Missing,
            _ => Self::Database(error),
        }
    }
}

impl From<sqlx::Error> for AdminAccountError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

pub enum AdminAccountChange {
    SetAdmin(bool),
    ResetPassword(BrowserPasswordHash),
    DisableTotp,
    Retire { locked_id: i64 },
}

pub struct AdminNewAccount<'a> {
    pub username: &'a str,
    pub email: &'a str,
    pub password: BrowserPasswordHash,
    pub is_admin: bool,
}

#[derive(sqlx::FromRow)]
struct AccountTarget {
    id: i64,
    username: String,
    is_admin: bool,
    active: bool,
}

impl Store {
    pub async fn admin_account_target_id(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        username: &str,
    ) -> Result<Option<i64>, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let user = target(&mut tx, username, false).await?;
        tx.commit().await?;
        Ok(user.map(|row| row.id))
    }

    pub async fn admin_create_account(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        account: AdminNewAccount<'_>,
        request: LoginContext<'_>,
    ) -> Result<i64, AdminAccountError> {
        if account.username.is_empty()
            || account.email.is_empty()
            || account.username.contains('\0')
            || account.email.contains('\0')
        {
            return Err(AdminAccountError::Invalid);
        }
        let mut tx = self.begin_account_lifecycle_change().await?;
        let admin = lock_site_admin(&mut tx, actor, credential)
            .await?
            .ok_or(AdminAccountError::Forbidden)?;
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(INSERT_USER)
                .bind(account.username)
                .bind(account.email)
                .bind(account.password.as_str())
                .bind(i64::from(account.is_admin))
                .bind(now()),
            fetch_one
        )
        .map_err(|error| {
            if account_namespace_conflict(&error) {
                AdminAccountError::Taken
            } else {
                error.into()
            }
        })?;
        audit_account(
            &mut tx,
            (actor, &admin),
            (id, account.username),
            request,
            "user.create",
            json!({"email": account.email, "is_admin": account.is_admin}),
        )
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn admin_change_account(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        username: &str,
        change: AdminAccountChange,
        request: LoginContext<'_>,
    ) -> Result<(), AdminAccountError> {
        let mut tx = self.begin_account_lifecycle_change().await?;
        let admin = lock_site_admin(&mut tx, actor, credential)
            .await?
            .ok_or(AdminAccountError::Forbidden)?;
        let user = target(&mut tx, username, true)
            .await?
            .ok_or(AdminAccountError::Missing)?;
        let (action, activity, detail) = match change {
            AdminAccountChange::SetAdmin(is_admin) => {
                if !user.active {
                    return Err(AdminAccountError::Inactive);
                }
                if !is_admin && user.is_admin {
                    let other: bool = storage_query!(
                        &mut tx,
                        sqlx::query_scalar(ANOTHER_ADMIN).bind(user.id),
                        fetch_one
                    )?;
                    if !other {
                        return Err(AdminAccountError::LastAdministrator);
                    }
                }
                storage_query!(
                    &mut tx,
                    sqlx::query("UPDATE users SET is_admin = $1, updated_at = $2 WHERE id = $3")
                        .bind(i64::from(is_admin))
                        .bind(now())
                        .bind(user.id),
                    execute
                )?;
                (
                    "user.set_admin",
                    Some("admin.set_admin"),
                    json!({"admin": is_admin}),
                )
            }
            AdminAccountChange::ResetPassword(password) => {
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "UPDATE users SET password_hash = $1, updated_at = $2 WHERE id = $3"
                    )
                    .bind(password.as_str())
                    .bind(now())
                    .bind(user.id),
                    execute
                )?;
                for table in ["sessions", "password_resets", "auth_challenges"] {
                    storage_query!(
                        &mut tx,
                        sqlx::query(sqlx::AssertSqlSafe(format!(
                            "DELETE FROM {table} WHERE user_id = $1"
                        )))
                        .bind(user.id),
                        execute
                    )?;
                }
                (
                    "user.reset_password",
                    Some("admin.reset_password"),
                    Value::Null,
                )
            }
            AdminAccountChange::DisableTotp => {
                storage_query!(
                    &mut tx,
                    sqlx::query("UPDATE users SET totp_secret = '', totp_enabled = 0, updated_at = $1 WHERE id = $2")
                        .bind(now()).bind(user.id), execute
                )?;
                delete_totp_login_challenges(&mut tx, user.id).await?;
                delete_recovery_codes(&mut tx, user.id).await?;
                ("user.disable_2fa", Some("admin.disable_totp"), Value::Null)
            }
            AdminAccountChange::Retire { locked_id } => {
                if user.id != locked_id {
                    return Err(AdminAccountError::TargetChanged);
                }
                change_account_in(&mut tx, user.id, AccountChange::Retire, None, None).await?;
                ("user.delete", None, Value::Null)
            }
        };
        if let Some(activity) = activity {
            let mut payload = detail.as_object().cloned().unwrap_or_default();
            payload.insert("target".into(), json!(user.username));
            storage_query!(
                &mut tx,
                sqlx::query("INSERT INTO activity_log (actor_id, kind, payload, created_at) VALUES ($1, $2, $3, $4)")
                    .bind(actor).bind(activity).bind(Value::Object(payload).to_string()).bind(now()), execute
            )?;
        }
        audit_account(
            &mut tx,
            (actor, &admin),
            (user.id, &user.username),
            request,
            action,
            detail,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn target(
    tx: &mut UploadTransaction,
    username: &str,
    lock: bool,
) -> Result<Option<AccountTarget>, sqlx::Error> {
    if username.is_empty() || username.contains('\0') {
        return Ok(None);
    }
    let name = tx.locking_sql("$1", "CAST($1 AS citext)");
    let locking = if lock {
        tx.locking_sql("", " FOR UPDATE OF u")
    } else {
        ""
    };
    let sql = format!(
        "SELECT u.id, CAST(u.username AS TEXT) AS username, u.is_admin <> 0 AS is_admin,
                u.deleted_at = '' AS active FROM users u WHERE u.username = {name}
                AND u.retired_at = ''{locking}"
    );
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(username),
        fetch_optional
    )
}

async fn audit_account(
    tx: &mut UploadTransaction,
    (actor, admin): (i64, &str),
    (target, username): (i64, &str),
    request: LoginContext<'_>,
    action: &str,
    detail: Value,
) -> anyhow::Result<()> {
    let detail = if detail.is_null() {
        String::new()
    } else {
        detail.to_string()
    };
    storage_query!(
        tx,
        sqlx::query("INSERT INTO audit_events
            (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
            VALUES ($1, $2, $3, $4, 'user', $5, $6, $7, $8, $9)")
            .bind(now()).bind(actor).bind(admin).bind(action).bind(target).bind(username)
            .bind(request.ip).bind(request.user_agent).bind(detail), execute
    ).context("audit site account administration")?;
    Ok(())
}
