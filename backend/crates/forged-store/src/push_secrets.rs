use crate::{Pool, Store, catalog::now};
use anyhow::{Context, Result, bail};
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretProtectionMode {
    Disabled,
    Monitor,
    Block,
}

impl SecretProtectionMode {
    pub fn parse(mode: &str) -> Result<Self> {
        Ok(match mode {
            "disabled" => Self::Disabled,
            "monitor" => Self::Monitor,
            "block" => Self::Block,
            _ => bail!("invalid secret protection mode"),
        })
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Monitor => "monitor",
            Self::Block => "block",
        }
    }
}

// UNION terminates even if organization parent links contain a cycle.
pub(crate) const REPOSITORY_POLICY: &str = "
    WITH RECURSIVE target(parent_id, mode) AS (
        SELECT r.org_id, COALESCE(p.mode, 'disabled')
        FROM repos r LEFT JOIN repo_secret_protection p ON p.repo_id = r.id
        WHERE r.id = $1
    ), ancestors(id, parent_id, mode) AS (
        SELECT o.id, o.parent_id, o.secret_protection_mode
        FROM orgs o JOIN target t ON o.id = t.parent_id
        UNION
        SELECT o.id, o.parent_id, o.secret_protection_mode
        FROM orgs o JOIN ancestors a ON o.id = a.parent_id
    )
    SELECT target.mode AS local_mode, COALESCE((SELECT mode FROM ancestors
        ORDER BY CASE mode WHEN 'block' THEN 2 WHEN 'monitor' THEN 1 ELSE 0 END DESC
        LIMIT 1), 'disabled') AS inherited_mode, target.parent_id AS org_id,
        (SELECT id FROM ancestors WHERE parent_id IS NULL) AS approval_root
    FROM target";

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct RepositoryPolicy {
    pub(crate) local_mode: String,
    pub(crate) inherited_mode: String,
    pub(crate) org_id: Option<i64>,
    pub(crate) approval_root: Option<i64>,
}

impl RepositoryPolicy {
    pub(crate) fn valid_root(&self) -> bool {
        match self.org_id {
            None => self.approval_root.is_none(),
            Some(_) => self.approval_root.is_some_and(|id| id > 0),
        }
    }

    pub(crate) fn effective_mode(&self) -> Result<SecretProtectionMode> {
        Ok(SecretProtectionMode::parse(&self.local_mode)?
            .max(SecretProtectionMode::parse(&self.inherited_mode)?))
    }
}

impl Store {
    pub async fn repo_secret_protection(&self, repo_id: i64) -> Result<SecretProtectionMode> {
        // The write pool rules out stale policy reads on a PostgreSQL replica.
        self.require_write_access()?;
        let policy: Option<RepositoryPolicy> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(REPOSITORY_POLICY)
                    .bind(repo_id)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(REPOSITORY_POLICY)
                    .bind(repo_id)
                    .fetch_optional(pool)
                    .await?
            }
        };
        policy
            .context("repository unavailable for secret protection")?
            .effective_mode()
    }

    /// Record the hook's redacted finding metadata in the shared audit log.
    pub async fn record_push_secret_scan(
        &self,
        repo_id: i64,
        pusher: &str,
        detail: &str,
    ) -> Result<()> {
        self.require_write_access()?;
        let username = match &self.pool {
            Pool::Sqlite(_) => "$4",
            Pool::Postgres(_) => "CAST($4 AS citext)",
        };
        let sql = format!(
            "WITH actor AS (
                SELECT id, CAST(username AS TEXT) AS name FROM users WHERE username = {username}
            ), target AS (
                SELECT CAST(COALESCE(o.name, u.username) AS TEXT) || '/' || r.name AS name
                FROM repos r JOIN users u ON u.id = r.owner_id
                LEFT JOIN orgs o ON o.id = r.org_id WHERE r.id = $2
            )
            INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id,
                                      target_name, detail)
            VALUES ($1, (SELECT id FROM actor), COALESCE((SELECT name FROM actor), ''),
                    'repo.secret_scan', 'repo', $2, COALESCE((SELECT name FROM target), ''), $3)"
        );

        macro_rules! insert {
            ($pool:expr) => {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(now())
                    .bind(repo_id)
                    .bind(detail)
                    .bind(pusher)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => insert!(pool)?,
            Pool::Postgres(pool) => insert!(pool)?,
        }
        Ok(())
    }
}
