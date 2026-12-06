use anyhow::{Context, Result};
use chrono::DateTime;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::{VISIBLE_ACTIVITY_REPOSITORY, VISIBLE_REPOSITORY_BY_ID},
};

const ACTIVITY_COLUMNS: &str = "a.id, r.id AS repo_id, r.name AS repo_name,
    CAST(COALESCE(o.name, owner_user.username) AS TEXT) AS repo_owner,
    actor.id AS actor_id, COALESCE(CAST(actor.username AS TEXT), '') AS actor_login,
    (a.actor_id IS NOT NULL AND actor.id IS NULL) AS inactive_actor,
    a.kind, a.payload, a.created_at,
    parent.name AS parent_name,
    CASE WHEN parent_org.id IS NOT NULL OR (parent.org_id IS NULL
            AND parent_owner.deleted_at = '' AND parent_owner.retired_at = '')
        THEN CAST(COALESCE(parent_org.name, parent_owner.username) AS TEXT) END AS parent_owner,
    EXISTS (SELECT 1 FROM audit_events e WHERE e.target_type = 'repo' AND e.target_id = r.id
        AND e.action = 'repo.transfer' AND rtrim(e.ts, 'Z') >= rtrim(a.created_at, 'Z'))
        AS before_transfer";

const ACTIVITY_JOINS: &str = "JOIN users owner_user ON owner_user.id = r.owner_id
    LEFT JOIN orgs o ON o.id = r.org_id
    LEFT JOIN users actor ON actor.id = a.actor_id AND actor.id > 0
        AND actor.deleted_at = '' AND actor.retired_at = ''
    LEFT JOIN repos parent ON parent.id = r.parent_id AND parent.deleted_at = '' AND parent.is_private = 0
    LEFT JOIN users parent_owner ON parent_owner.id = parent.owner_id
    LEFT JOIN orgs parent_org ON parent_org.id = parent.org_id";

const ACTIVE_NAMESPACE: &str = "(o.id IS NOT NULL OR (r.org_id IS NULL
    AND owner_user.deleted_at = '' AND owner_user.retired_at = ''))";

#[derive(Serialize)]
pub struct RepositoryActivity {
    id: i64,
    actor: String,
    kind: String,
    payload: Option<Map<String, Value>>,
    created_at: String,
}

#[derive(Serialize)]
pub struct GlobalActivity {
    id: i64,
    repo_id: i64,
    repo_owner: String,
    repo_name: String,
    actor_id: i64,
    actor_login: String,
    action: String,
    detail: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct ActivityRow {
    id: Option<i64>,
    repo_id: i64,
    repo_owner: String,
    repo_name: String,
    actor_id: Option<i64>,
    actor_login: String,
    inactive_actor: bool,
    kind: Option<String>,
    payload: Option<String>,
    created_at: Option<String>,
    parent_name: Option<String>,
    parent_owner: Option<String>,
    before_transfer: bool,
}

impl Store {
    pub async fn record_repository_activity(
        &self,
        repo: i64,
        actor: i64,
        action: &str,
        detail: &serde_json::Value,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID} AND $2 > 0)
             INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
             SELECT id, $2, $3, $4, $5 FROM visible_repo"
        );
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor)
                .bind(action)
                .bind(detail.to_string())
                .bind(now()),
            execute
        )?;
        tx.commit().await.context("record repository activity")
    }

    pub(crate) async fn profile_activity(
        &self,
        user: i64,
        viewer: i64,
    ) -> Result<Vec<RepositoryActivity>> {
        let sql = format!(
            "SELECT * FROM (
                 SELECT {ACTIVITY_COLUMNS}
                 FROM activity_log a JOIN repos r ON r.id = a.repo_id
                 {ACTIVITY_JOINS}
                 WHERE a.actor_id = $1 AND actor.id IS NOT NULL AND {ACTIVE_NAMESPACE}
                     AND EXISTS ({VISIBLE_ACTIVITY_REPOSITORY})
             ) visible WHERE NOT before_transfer
             ORDER BY created_at DESC, id DESC LIMIT 30"
        );
        let rows: Vec<ActivityRow> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(user)
                    .bind(viewer)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(user)
                    .bind(viewer)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list visible repository activity on user profile")?;
        Ok(rows.into_iter().filter_map(ActivityRow::profile).collect())
    }

    pub async fn repository_activity(
        &self,
        repository: &ReadableRepository,
        actor_id: Option<i64>,
        limit: i64,
    ) -> Result<Option<Vec<RepositoryActivity>>> {
        // Keep a row for an accessible repository with no activity. A missing
        // row means its live namespace or visibility no longer permits the read.
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT {ACTIVITY_COLUMNS}
             FROM visible_repo v JOIN repos r ON r.id = v.id
             LEFT JOIN activity_log a ON a.repo_id = r.id
             {ACTIVITY_JOINS}
             WHERE {ACTIVE_NAMESPACE}
             ORDER BY a.created_at DESC, a.id DESC LIMIT $3"
        );
        let actor_id = actor_id.unwrap_or(0);
        let limit = activity_limit(limit);
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repository.id)
                    .bind(actor_id)
                    .bind(limit)
                    .fetch_all($pool)
                    .await
            };
        }
        let rows: Vec<ActivityRow> = match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("list repository activity")?;
        if !rows.first().is_some_and(|row| {
            row.repo_owner == repository.namespace && row.repo_name == repository.name
        }) {
            return Ok(None);
        }
        Ok(Some(
            rows.into_iter()
                .filter_map(ActivityRow::repository)
                .collect(),
        ))
    }

    pub async fn global_activity(&self, limit: i64) -> Result<Vec<GlobalActivity>> {
        let sql = format!(
            "SELECT {ACTIVITY_COLUMNS}
             FROM activity_log a JOIN repos r ON r.id = a.repo_id
             {ACTIVITY_JOINS}
             WHERE r.is_private = 0 AND r.deleted_at = '' AND {ACTIVE_NAMESPACE}
             ORDER BY a.id DESC LIMIT $1"
        );
        let limit = activity_limit(limit);
        let rows: Vec<ActivityRow> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(limit)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list global activity")?;
        Ok(rows.into_iter().filter_map(ActivityRow::global).collect())
    }
}

impl ActivityRow {
    fn profile(mut self) -> Option<RepositoryActivity> {
        let id = self.id?;
        let mut payload = self.safe_payload().0.unwrap_or_default();
        payload.insert(
            "repo".into(),
            serde_json::json!({"id": self.repo_id, "owner": self.repo_owner, "name": self.repo_name}),
        );
        Some(RepositoryActivity {
            id,
            actor: self.actor_login,
            kind: self.kind.unwrap_or_default(),
            payload: Some(payload),
            created_at: timestamp(self.created_at.as_deref().unwrap_or_default(), false),
        })
    }

    fn repository(mut self) -> Option<RepositoryActivity> {
        let id = self.id?;
        let payload = self.safe_payload().0;
        Some(RepositoryActivity {
            id,
            actor: self.actor_login,
            kind: self.kind.unwrap_or_default(),
            payload,
            created_at: timestamp(self.created_at.as_deref().unwrap_or_default(), false),
        })
    }

    fn global(mut self) -> Option<GlobalActivity> {
        let id = self.id?;
        let (payload, changed) = self.safe_payload();
        let detail = match (payload, changed) {
            (Some(payload), true) => Value::Object(payload).to_string(),
            (Some(_), false) => self.payload.unwrap_or_default(),
            (None, _)
                if self
                    .payload
                    .as_deref()
                    .is_some_and(|raw| raw.trim() == "null") =>
            {
                self.payload.unwrap_or_default()
            }
            (None, _) => String::new(),
        };
        Some(GlobalActivity {
            id,
            repo_id: self.repo_id,
            repo_owner: self.repo_owner,
            repo_name: self.repo_name,
            actor_id: self.actor_id.unwrap_or_default(),
            actor_login: self.actor_login,
            action: self.kind.unwrap_or_default(),
            detail,
            created_at: timestamp(self.created_at.as_deref().unwrap_or_default(), true),
        })
    }

    fn safe_payload(&mut self) -> (Option<Map<String, Value>>, bool) {
        // Ownership can change while old payloads still name the former namespace.
        if self.before_transfer || self.inactive_actor {
            return self.redact();
        }
        let payload = self
            .payload
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let Some(mut payload): Option<Map<String, Value>> = payload else {
            return (None, false);
        };
        let kind = self.kind.as_deref().unwrap_or_default();
        if payload
            .get("repo")
            .is_some_and(|repo| !matches_slug(repo.as_object(), &self.repo_owner, &self.repo_name))
            || (kind == "repo.created"
                && !matches_slug(Some(&payload), &self.repo_owner, &self.repo_name))
        {
            return self.redact();
        }

        let mut changed = false;
        if kind == "repo.imported" {
            changed |= payload.remove("source_url").is_some();
        }
        if kind == "repo.forked"
            && !self
                .parent_owner
                .as_deref()
                .zip(self.parent_name.as_deref())
                .is_some_and(|(owner, name)| {
                    matches_slug(
                        payload.get("parent").and_then(Value::as_object),
                        owner,
                        name,
                    )
                })
        {
            changed |= payload.remove("parent").is_some();
        }
        if let Some(pr) = payload.get_mut("pr").and_then(Value::as_object_mut)
            && pr
                .get("source_branch")
                .and_then(Value::as_str)
                .is_some_and(|branch| branch.starts_with("refs/forks/"))
        {
            pr.remove("source_branch");
            pr.remove("source_branch_name");
            changed = true;
        }
        (Some(payload), changed)
    }

    fn redact(&mut self) -> (Option<Map<String, Value>>, bool) {
        self.actor_id = None;
        self.actor_login.clear();
        (Some(Map::new()), true)
    }
}

fn matches_slug(value: Option<&Map<String, Value>>, owner: &str, name: &str) -> bool {
    value.is_some_and(|value| {
        value.get("owner").and_then(Value::as_str) == Some(owner)
            && value.get("name").and_then(Value::as_str) == Some(name)
    })
}

fn activity_limit(limit: i64) -> i64 {
    if (1..=200).contains(&limit) {
        limit
    } else {
        50
    }
}

fn timestamp(value: &str, fractional: bool) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|time| {
            if !fractional {
                return time.format("%Y-%m-%dT%H:%M:%SZ").to_string();
            }
            let seconds = time.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
            let offset = time.format("%:z").to_string();
            let suffix = if offset == "+00:00" { "Z" } else { &offset };
            format!(
                "{}{suffix}",
                seconds.trim_end_matches('0').trim_end_matches('.')
            )
        })
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned())
}
