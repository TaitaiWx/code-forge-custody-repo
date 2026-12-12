use crate::{Pool, Store};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDateTime};

// Repository ID and viewer ID for queries that are already scoped to a canonical
// repository. Anonymous public reads pass zero as the viewer.
macro_rules! visible_repository {
    ($repository:literal) => {
        visible_repository!($repository, "$2")
    };
    ($repository:literal, $viewer:literal) => {
        concat!(
            "SELECT r.id FROM repos r
    LEFT JOIN users actor ON actor.id = ",
            $viewer,
            " AND actor.id > 0
        AND actor.deleted_at = '' AND actor.retired_at = ''
    WHERE r.id = ",
            $repository,
            " AND r.deleted_at = '' AND (",
            $viewer,
            " = 0 OR actor.id IS NOT NULL)
        AND (r.is_private = 0 OR actor.is_admin <> 0
            OR (r.org_id IS NULL AND r.owner_id = actor.id)
            OR EXISTS (SELECT 1 FROM org_members m
                WHERE m.org_id = r.org_id AND m.user_id = actor.id AND m.role <> '')
            OR EXISTS (SELECT 1 FROM repo_collaborators rc
                WHERE rc.repo_id = r.id AND rc.user_id = actor.id))"
        )
    };
}

pub(crate) const VISIBLE_REPOSITORY_BY_ID: &str = visible_repository!("$1");
pub(crate) const VISIBLE_PIPELINE_REPOSITORY: &str =
    visible_repository!("p.repo_id", "history_viewer.id");
pub(crate) const VISIBLE_INDEXED_REPOSITORY: &str = visible_repository!("f.repo_id");
pub(crate) const VISIBLE_ENTITY_REPOSITORY: &str = visible_repository!("e.id");
pub(crate) const VISIBLE_PROFILE_REPOSITORY: &str = visible_repository!("c.repo_id");
pub(crate) const VISIBLE_ACTIVITY_REPOSITORY: &str = visible_repository!("a.repo_id");
pub(crate) const VISIBLE_ORGANIZATION_REPOSITORY: &str = visible_repository!("repo.id");

#[derive(Debug)]
pub enum RepoRead {
    NotFound,
    Unauthenticated,
    Forbidden,
    Allowed(ReadableRepository),
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct ReadableRepository {
    pub id: i64,
    pub namespace: String,
    #[sqlx(default)]
    pub org_id: Option<i64>,
    pub name: String,
    pub description: String,
    pub is_private: bool,
    pub is_archived: bool,
    pub wiki_enabled: bool,
    pub parent_id: Option<i64>,
    pub default_branch: String,
    pub updated_at: String,
    pub can_write: bool,
    #[sqlx(default)]
    pub can_admin: bool,
}

impl ReadableRepository {
    pub(crate) fn normalize_updated_at(&mut self) {
        self.updated_at = DateTime::parse_from_rfc3339(&self.updated_at)
            .or_else(|_| {
                NaiveDateTime::parse_from_str(&self.updated_at, "%Y-%m-%d %H:%M:%S%.f")
                    .map(|timestamp| timestamp.and_utc().fixed_offset())
            })
            .map(|timestamp| timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned());
    }
}

#[derive(sqlx::FromRow)]
struct RepositoryReadRow {
    #[sqlx(flatten)]
    repository: ReadableRepository,
    authenticated: bool,
    can_read: bool,
}

impl Store {
    pub async fn can_read_repository_id(&self, repository: i64, actor: i64) -> Result<bool> {
        let sql = VISIBLE_REPOSITORY_BY_ID;
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_scalar::<_, i64>(sql)
                    .bind(repository)
                    .bind(actor)
                    .fetch_optional($pool)
                    .await
            };
        }
        let visible = match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("check repository access by ID")?;
        Ok(visible.is_some())
    }

    /// Returns the canonical repository and the active actor's access from one database snapshot.
    pub async fn read_repository(
        &self,
        namespace: &str,
        name: &str,
        actor_id: Option<i64>,
    ) -> Result<RepoRead> {
        let (namespace_arg, name_collation) = match &self.pool {
            Pool::Sqlite(_) => ("$1", ""),
            Pool::Postgres(_) => ("CAST($1 AS citext)", " COLLATE \"C\""),
        };
        // Read and write permissions check direct organization roles and
        // repository collaborators, excluding disabled or retired actors.
        let sql = format!(
            "WITH candidate AS (
                SELECT r.id, r.org_id, CAST(COALESCE(o.name, repo_owner.username) AS TEXT) AS namespace,
                    r.name, r.description, (r.is_private <> 0) AS is_private,
                    (r.is_archived <> 0) AS is_archived, (r.wiki_enabled <> 0) AS wiki_enabled,
                    r.parent_id, r.default_branch, r.updated_at,
                    (viewer.id IS NOT NULL) AS authenticated,
                    (COALESCE(viewer.is_admin <> 0, FALSE)
                     OR (r.org_id IS NULL AND COALESCE(r.owner_id = viewer.id, FALSE)))
                       AS admin_or_personal_owner,
                    COALESCE(membership.role, '') AS org_role,
                    (collaborator.user_id IS NOT NULL) AS is_collaborator,
                    COALESCE(collaborator.perm, '') AS collaborator_perm
                FROM repos r
                JOIN users repo_owner ON repo_owner.id = r.owner_id
                LEFT JOIN orgs o ON o.id = r.org_id
                LEFT JOIN users viewer ON viewer.id = $3 AND viewer.id > 0
                    AND viewer.deleted_at = '' AND viewer.retired_at = ''
                LEFT JOIN org_members membership ON membership.org_id = r.org_id
                    AND membership.user_id = viewer.id
                LEFT JOIN repo_collaborators collaborator ON collaborator.repo_id = r.id
                    AND collaborator.user_id = viewer.id
                WHERE r.deleted_at = ''
                    AND LOWER(r.name{name_collation}) = LOWER(CAST($2 AS TEXT){name_collation})
                    AND ((r.org_id IS NULL AND r.owner_id = (
                            SELECT id FROM users WHERE username = {namespace_arg}
                        )) OR r.org_id = (
                            SELECT id FROM orgs WHERE name = {namespace_arg}
                        ))
            )
            SELECT id, org_id, namespace, name, description, is_private, is_archived,
                wiki_enabled, parent_id, default_branch, updated_at, authenticated,
                (NOT is_private OR admin_or_personal_owner OR org_role <> ''
                    OR is_collaborator) AS can_read,
                (admin_or_personal_owner OR org_role IN ('owner', 'admin')) AS can_admin,
                (NOT is_archived AND (admin_or_personal_owner
                    OR org_role IN ('owner', 'admin', 'member')
                    OR collaborator_perm IN ('write', 'admin'))) AS can_write
            FROM candidate LIMIT 2"
        );
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(namespace)
                    .bind(name)
                    .bind(actor_id)
                    .fetch_all($pool)
                    .await
            };
        }
        let mut rows: Vec<RepositoryReadRow> = match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("load active repository access")?;
        ensure!(rows.len() <= 1, "ambiguous repository namespace");
        let Some(row) = rows.pop() else {
            return Ok(RepoRead::NotFound);
        };
        if !row.can_read {
            return Ok(if row.authenticated {
                RepoRead::Forbidden
            } else {
                RepoRead::Unauthenticated
            });
        }

        let mut repository = row.repository;
        repository.normalize_updated_at();
        Ok(RepoRead::Allowed(repository))
    }
}
