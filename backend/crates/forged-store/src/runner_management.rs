use anyhow::{Context, Result};

use crate::{Pool, RunnerScope, Store};

pub struct RunnerAuditContext<'a> {
    pub actor_id: i64,
    pub actor_name: &'a str,
    pub ip: &'a str,
    pub user_agent: &'a str,
}

#[derive(sqlx::FromRow)]
pub struct RunnerScopeAccess {
    pub scope_exists: bool,
    pub is_active: bool,
    pub can_read: bool,
    pub can_admin: bool,
}

// The direct role of the selected organization is also the role used for a
// repository it owns. A parent organization role does not grant access.
pub(crate) const RUNNER_SCOPE_ACCESS: &str = "
    WITH runner_scope AS (
        SELECT CAST($1 AS BIGINT) AS repo_id, CAST($2 AS BIGINT) AS org_id
    ), scope_access AS (
        SELECT (s.repo_id IS NULL OR r.id IS NOT NULL) AND (s.org_id IS NULL OR o.id IS NOT NULL)
                   AS scope_exists,
               (s.repo_id IS NULL OR COALESCE(r.deleted_at = '', FALSE)) AS is_active,
               (COALESCE(actor.is_admin <> 0, FALSE)
                OR ((s.repo_id IS NULL OR s.org_id IS NULL)
                    AND (COALESCE(r.org_id IS NULL AND r.owner_id = actor.id, FALSE)
                         OR COALESCE(m.role IN ('owner', 'admin'), FALSE)))) AS can_admin,
               (actor.id IS NOT NULL AND r.id IS NOT NULL AND r.deleted_at = ''
                AND (r.is_private = 0 OR actor.is_admin <> 0
                     OR (r.org_id IS NULL AND r.owner_id = actor.id)
                     OR COALESCE(m.role, '') <> '' OR c.user_id IS NOT NULL)) AS can_read
        FROM runner_scope s
        LEFT JOIN repos r ON r.id = s.repo_id
        LEFT JOIN orgs o ON o.id = s.org_id
        LEFT JOIN users actor ON actor.id = $3 AND actor.id > 0
            AND actor.deleted_at = '' AND actor.retired_at = ''
        LEFT JOIN org_members m ON m.org_id = COALESCE(s.org_id, r.org_id) AND m.user_id = actor.id
        LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = actor.id
    )";

pub(crate) const RUNNER_AUDIT_INSERT: &str = "
    INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
    VALUES ($1, $2, $3, $4, 'runner', $5, $6, $7, $8, $9)";

impl Store {
    pub async fn runner_scope_access(
        &self,
        actor_id: i64,
        scope: &RunnerScope,
    ) -> Result<RunnerScopeAccess> {
        let sql = format!("{RUNNER_SCOPE_ACCESS} SELECT * FROM scope_access");
        macro_rules! load_access {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(scope.repo_id)
                    .bind(scope.org_id)
                    .bind(actor_id)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => load_access!(pool),
            Pool::Postgres(pool) => load_access!(pool),
        }
        .context("load Runner scope access")
    }
}
