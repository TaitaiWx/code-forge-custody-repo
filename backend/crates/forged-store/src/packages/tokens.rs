use anyhow::{Context, Result, anyhow};
use jiff::Timestamp;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Pool, query_packages};
use crate::{
    AccountCredential, Identity, LoginContext, Store, VerifiedPassword,
    account_credentials::lock_account_credential,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER, Usage},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub const REGISTRY_TOKEN_PREFIX: &str = "fpr_";
const TOKEN_FIELDS: &str = "id, name, scope, created_at, last_used_at";
pub(super) const PASSWORD_POLICY: &str = "u.totp_enabled = 0
    AND NOT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND require_2fa_global <> 0)
    AND NOT EXISTS (SELECT 1 FROM org_members m JOIN orgs o ON o.id = m.org_id
                    WHERE m.user_id = u.id AND o.require_2fa <> 0)";

#[derive(Serialize, sqlx::FromRow)]
pub struct RegistryToken {
    pub id: i64,
    pub name: String,
    pub scope: String,
    pub created_at: String,
    pub last_used_at: String,
}

#[derive(Clone, Copy)]
pub enum RegistryResource<'a> {
    Ping,
    Unscoped,
    Image { owner: &'a str, name: &'a str },
}

pub struct RegistryScope(String);

fn repository_scope(value: &str) -> Option<(&str, &str, bool)> {
    let (path, actions) = value.strip_prefix("repository:")?.split_once(':')?;
    let (owner, name) = path.split_once('/')?;
    if path.len() > 255
        || !path.split('/').all(|segment| {
            segment.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && segment.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_' | b'.')
                })
        })
    {
        return None;
    }
    match actions {
        "pull" => Some((owner, name, false)),
        "pull,push" => Some((owner, name, true)),
        _ => None,
    }
}

impl RegistryScope {
    pub(super) fn from_record(value: String) -> Self {
        Self(value)
    }
    pub fn parse(value: &str) -> Option<Self> {
        if value.starts_with("repository:") {
            return repository_scope(value).map(|_| Self(value.into()));
        }
        if value.len() > 256 {
            return None;
        }
        if value.trim().is_empty() {
            return Some(Self("read:packages,write:packages".into()));
        }
        value
            .split(',')
            .map(str::trim)
            .all(|permission| is_write(permission) || is_read(permission))
            .then(|| Self(value.into()))
    }

    pub fn allows(&self, write: bool, resource: RegistryResource<'_>) -> bool {
        if self.0.starts_with("repository:") {
            return repository_scope(&self.0).is_some_and(|(owner, name, push)| match resource {
                RegistryResource::Ping => !write,
                RegistryResource::Unscoped => false,
                RegistryResource::Image {
                    owner: requested_owner,
                    name: requested_name,
                } => (!write || push) && owner == requested_owner && name == requested_name,
            });
        }
        self.0
            .split(',')
            .map(str::trim)
            .any(|permission| is_write(permission) || (!write && is_read(permission)))
    }
}

fn is_read(value: &str) -> bool {
    matches!(value, "read:packages" | "registry:read" | "read")
}

fn is_write(value: &str) -> bool {
    matches!(value, "write:packages" | "registry:write" | "write")
}

impl Store {
    pub async fn authenticate_registry_token(
        &self,
        token: &[u8],
        write: bool,
        resource: RegistryResource<'_>,
    ) -> Result<Option<Identity>> {
        if !token.starts_with(REGISTRY_TOKEN_PREFIX.as_bytes()) || token.len() > 256 {
            return Ok(None);
        }
        #[derive(sqlx::FromRow)]
        struct Viewer {
            #[sqlx(flatten)]
            identity: Identity,
            scope: String,
            last_used_at: String,
            expires_at: String,
        }
        let digest = hex::encode(Sha256::digest(token));
        let sql = format!("SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
            u.is_admin <> 0 AS is_admin, u.email_verified_at, t.scope, t.last_used_at, t.expires_at
            FROM users u JOIN registry_tokens t ON u.id = t.user_id WHERE t.token_hash = $1 AND {ACTIVE_USER}");
        let viewer: Option<Viewer> =
            query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(&digest)
                .fetch_optional(pool)
                .await)
            .context("authenticate registry token")?;
        let Some(viewer) = viewer.filter(|viewer| {
            (viewer.expires_at.is_empty()
                || viewer
                    .expires_at
                    .parse::<Timestamp>()
                    .is_ok_and(|expires| expires > Timestamp::now()))
                && RegistryScope(viewer.scope.clone()).allows(write, resource)
        }) else {
            return Ok(None);
        };
        self.record_credential_use(Usage::RegistryToken, &digest, Some(&viewer.last_used_at))
            .await;
        Ok(Some(viewer.identity))
    }

    pub async fn authenticate_registry_password(
        &self,
        VerifiedPassword(checked): &VerifiedPassword,
    ) -> Result<Option<Identity>> {
        let sql = format!(
            "{ACTIVE_IDENTITY} WHERE u.id = $1 AND u.password_hash = $2 AND {ACTIVE_USER} AND {PASSWORD_POLICY}"
        );
        query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(checked.id)
            .bind(&checked.password_hash)
            .fetch_optional(pool)
            .await)
        .context("recheck registry password and second-factor policy")
    }

    pub async fn registry_tokens(&self, user: i64) -> Result<Vec<RegistryToken>> {
        let sql = format!("SELECT {TOKEN_FIELDS} FROM registry_tokens WHERE user_id = $1
            AND EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND {ACTIVE_USER}) ORDER BY created_at DESC, id DESC");
        query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(user)
            .fetch_all(pool)
            .await)
        .context("list registry tokens")
    }

    pub async fn create_registry_token(
        &self,
        user: &Identity,
        issuer: AccountCredential<'_>,
        name: &str,
        scope: RegistryScope,
        request: LoginContext<'_>,
    ) -> Result<Option<(RegistryToken, String)>> {
        let mut tx = self.begin_storage_transaction().await?;
        if !registry_token_account(&mut tx, user.id, issuer).await? {
            return Ok(None);
        }
        let mut random = [0u8; 24];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow!("generate registry token: {error}"))?;
        let token = format!("{REGISTRY_TOKEN_PREFIX}{}", hex::encode(random));
        let hash = hex::encode(Sha256::digest(&token));
        let sql = format!(
            "INSERT INTO registry_tokens (user_id, token_hash, name, scope, created_at)
            VALUES ($1, $2, $3, $4, $5) RETURNING {TOKEN_FIELDS}"
        );
        let metadata: RegistryToken = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(user.id)
                .bind(hash)
                .bind(name)
                .bind(scope.0)
                .bind(now()),
            fetch_one
        )
        .context("create registry token")?;
        audit_token(
            &mut tx,
            user,
            request,
            "registry_token.create",
            serde_json::json!({"token_id": metadata.id, "name": name}),
        )
        .await?;
        tx.commit().await.context("commit registry credential")?;
        Ok(Some((metadata, token)))
    }

    pub async fn delete_registry_token(
        &self,
        user: &Identity,
        issuer: AccountCredential<'_>,
        id: i64,
        request: LoginContext<'_>,
    ) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        if !registry_token_account(&mut tx, user.id, issuer).await? {
            return Ok(false);
        }
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(
                "DELETE FROM registry_tokens WHERE id = $1 AND user_id = $2 RETURNING id"
            )
            .bind(id)
            .bind(user.id),
            fetch_optional
        )
        .context("revoke registry token")?;
        if let Some(id) = id {
            audit_token(
                &mut tx,
                user,
                request,
                "registry_token.delete",
                serde_json::json!({"token_id": id}),
            )
            .await?;
        }
        tx.commit()
            .await
            .context("commit registry credential revocation")?;
        Ok(id.is_some())
    }
}

async fn registry_token_account(
    tx: &mut UploadTransaction,
    user: i64,
    issuer: AccountCredential<'_>,
) -> Result<bool> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let sql = format!("SELECT u.id FROM users u WHERE u.id = $1 AND {ACTIVE_USER}
        AND (u.is_admin <> 0 OR NOT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)){lock}");
    let active = storage_query!(
        tx,
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(user),
        fetch_optional
    )
    .context("check registry token account")?;
    Ok(active.is_some() && lock_account_credential(tx, user, issuer).await?)
}

async fn audit_token(
    tx: &mut UploadTransaction,
    user: &Identity,
    request: LoginContext<'_>,
    action: &str,
    detail: serde_json::Value,
) -> Result<()> {
    storage_query!(tx, sqlx::query(
        "INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
         VALUES ($1, $2, $3, $4, 'user', $2, $3, $5, $6, $7)"
    ).bind(now()).bind(user.id).bind(&user.username).bind(action).bind(request.ip).bind(request.user_agent)
        .bind(detail.to_string()), execute).context("audit registry token change")
}
