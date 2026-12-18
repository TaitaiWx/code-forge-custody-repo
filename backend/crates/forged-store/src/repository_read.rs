use crate::{Pool, Store, lfs_write::MAINTENANCE_MESSAGE};
use anyhow::{Context, Result};
use jiff::{Timestamp, civil::DateTime};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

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

pub(crate) const VISIBLE_REQUESTED_REPOSITORY: &str =
    visible_repository!("(SELECT MIN(id) FROM requested HAVING COUNT(*) = 1)", "$3");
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
        self.updated_at = self
            .updated_at
            .parse::<Timestamp>()
            .or_else(|_| {
                self.updated_at
                    .parse::<DateTime>()
                    .and_then(|timestamp| jiff::tz::Offset::UTC.to_timestamp(timestamp))
            })
            .map(|timestamp| format!("{timestamp:.0}"))
            .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned());
    }
}

#[derive(Clone, sqlx::FromRow)]
pub(super) struct RepositoryReadRow {
    #[sqlx(flatten)]
    repository: ReadableRepository,
    requested_actor: i64,
    authenticated: bool,
    can_read: bool,
    maintenance: bool,
}

#[derive(Hash, PartialEq, Eq, Clone)]
enum Locator {
    Path(String, String),
    Known(i64, String),
}

#[derive(Hash, PartialEq, Eq, Clone)]
pub(super) struct AccessKey {
    locator: Locator,
    mutation: bool,
}

pub(super) type PendingAccess = forged_concurrency::InFlight<
    AccessKey,
    i64,
    (Arc<HashMap<i64, RepositoryReadRow>>, Instant, Duration),
    sqlx::Error,
>;

pub struct RepositoryAccess {
    pub read: RepoRead,
    pub maintenance: bool,
    pub pool_wait: Duration,
    pub query: Duration,
}

#[derive(Clone, Copy)]
pub enum RepositoryKey<'a> {
    Path(&'a str, &'a str),
    Known(&'a ReadableRepository),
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
        Ok(self
            .repository_access(RepositoryKey::Path(namespace, name), actor_id, false)
            .await?
            .read)
    }

    pub async fn recheck_repository(
        &self,
        expected: &ReadableRepository,
        actor_id: Option<i64>,
    ) -> Result<RepoRead> {
        Ok(self
            .repository_access(RepositoryKey::Known(expected), actor_id, false)
            .await?
            .read)
    }

    pub async fn repository_mutation_access(
        &self,
        namespace: &str,
        name: &str,
        actor_id: i64,
    ) -> Result<RepositoryAccess> {
        self.repository_access(RepositoryKey::Path(namespace, name), Some(actor_id), true)
            .await
    }

    pub(crate) fn repository_predicate(&self, key: RepositoryKey<'_>) -> String {
        if matches!(key, RepositoryKey::Known(_)) {
            return "r.id = $1 AND r.name = $2".to_owned();
        }
        let (namespace_arg, name_collation) = match &self.pool {
            Pool::Sqlite(_) => ("$1", ""),
            Pool::Postgres(_) => ("CAST($1 AS citext)", " COLLATE \"C\""),
        };
        format!(
            "LOWER(r.name{name_collation}) = LOWER(CAST($2 AS TEXT){name_collation})
                 AND ((r.org_id IS NULL AND r.owner_id = (
                        SELECT id FROM users WHERE username = {namespace_arg}
                    )) OR r.org_id = (
                        SELECT id FROM orgs WHERE name = {namespace_arg}
                    ))"
        )
    }

    async fn repository_access(
        &self,
        key: RepositoryKey<'_>,
        actor_id: Option<i64>,
        mutation: bool,
    ) -> Result<RepositoryAccess> {
        let started = Instant::now();
        let access = AccessKey {
            locator: match key {
                RepositoryKey::Path(namespace, name) => {
                    Locator::Path(namespace.to_owned(), name.to_owned())
                }
                RepositoryKey::Known(repo) => Locator::Known(repo.id, repo.name.clone()),
            },
            mutation,
        };
        let actor = actor_id.unwrap_or_default();
        let (rows, acquired, query) = crate::snapshot_read!(self, repositories, access, actor, conn, actors, {
            let acquired = Instant::now();
            let predicate = self.repository_predicate(key);
            let (requested, input) = self.requested_values("$3", &actors)?;
            let maintenance = if mutation {
                format!("EXISTS ({MAINTENANCE_MESSAGE})")
            } else {
                "FALSE".to_owned()
            };
            let sql = format!(
                "WITH candidate AS (
                    SELECT CAST(requested.value AS BIGINT) AS requested_actor, r.id, r.org_id, CAST(COALESCE(o.name, repo_owner.username) AS TEXT) AS namespace,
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
                    CROSS JOIN {requested} requested
                    LEFT JOIN users viewer ON viewer.id = CAST(requested.value AS BIGINT) AND viewer.id > 0
                        AND viewer.deleted_at = '' AND viewer.retired_at = ''
                    LEFT JOIN org_members membership ON membership.org_id = r.org_id
                        AND membership.user_id = viewer.id
                    LEFT JOIN repo_collaborators collaborator ON collaborator.repo_id = r.id
                        AND collaborator.user_id = viewer.id
                    WHERE r.deleted_at = '' AND {predicate}
                )
                SELECT requested_actor, id, org_id, namespace, name, description, is_private, is_archived,
                    wiki_enabled, parent_id, default_branch, updated_at, authenticated, {maintenance} AS maintenance,
                    (NOT is_private OR admin_or_personal_owner OR org_role <> ''
                        OR is_collaborator) AS can_read,
                    (admin_or_personal_owner OR org_role IN ('owner', 'admin')) AS can_admin,
                    (NOT is_archived AND (admin_or_personal_owner
                        OR org_role IN ('owner', 'admin', 'member')
                        OR collaborator_perm IN ('write', 'admin'))) AS can_write
                FROM candidate LIMIT $4"
            );
            let query = sqlx::query_as(sqlx::AssertSqlSafe(sql));
            let rows: Vec<RepositoryReadRow> = match key {
                RepositoryKey::Path(namespace, name) => query.bind(namespace).bind(name),
                RepositoryKey::Known(repo) => query.bind(repo.id).bind(&repo.name),
            }
            .bind(input)
            .bind(actors.len() as i64 + 1)
            .fetch_all(&mut *conn)
            .await?;
            let mut by_actor = HashMap::with_capacity(rows.len());
            for row in rows {
                if by_actor.insert(row.requested_actor, row).is_some() {
                    return Err(sqlx::Error::Protocol("ambiguous repository namespace".into()));
                }
            }
            Ok((Arc::new(by_actor), acquired, acquired.elapsed()))
        }).context("load active repository access")?;
        let pool_wait = acquired.duration_since(started);
        let (read, maintenance) = match rows.get(&actor).cloned() {
            Some(mut row) if row.can_read => {
                row.repository.normalize_updated_at();
                (RepoRead::Allowed(row.repository), row.maintenance)
            }
            Some(row) if row.authenticated => (RepoRead::Forbidden, row.maintenance),
            Some(row) => (RepoRead::Unauthenticated, row.maintenance),
            None => (
                RepoRead::NotFound,
                mutation && self.storage_maintenance_message().await?.is_some(),
            ),
        };
        Ok(RepositoryAccess {
            read,
            maintenance,
            pool_wait,
            query,
        })
    }
}
