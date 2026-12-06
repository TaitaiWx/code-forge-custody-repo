use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    Pool, ReadableRepository, RepositoryActivity, Store,
    repository_read::VISIBLE_PROFILE_REPOSITORY,
};

use crate::search::search_input;

pub struct PublicProfile {
    pub user: PublicProfileUser,
    pub repos: Vec<ReadableRepository>,
    pub starred: Vec<ReadableRepository>,
    pub activity: Vec<RepositoryActivity>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PublicProfileUser {
    id: i64,
    username: String,
    email: String,
    is_admin: bool,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct ProfileRepository {
    #[sqlx(flatten)]
    repository: ReadableRepository,
    starred: bool,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct UserSearchHit {
    username: String,
    email: String,
    is_admin: bool,
}

impl Store {
    pub async fn search_users(&self, viewer: i64, input: &str) -> Result<Vec<UserSearchHit>> {
        let input = search_input(input)?;
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!(
            "%{}%",
            input
                .to_lowercase()
                .replace('!', "!!")
                .replace('%', "!%")
                .replace('_', "!_")
        );
        let sql = "SELECT CAST(u.username AS TEXT) AS username, (u.is_admin <> 0) AS is_admin,
                          CASE WHEN actor.id = u.id OR actor.is_admin <> 0
                               THEN CAST(u.email AS TEXT) ELSE '' END AS email
                   FROM users u JOIN users actor ON actor.id = $2
                       AND actor.deleted_at = '' AND actor.retired_at = ''
                   WHERE u.deleted_at = '' AND u.retired_at = ''
                       AND (LOWER(CAST(u.username AS TEXT)) LIKE $1 ESCAPE '!'
                           OR ((actor.id = u.id OR actor.is_admin <> 0)
                               AND LOWER(CAST(u.email AS TEXT)) LIKE $1 ESCAPE '!'))
                   ORDER BY u.username LIMIT 10";
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(pattern)
                    .bind(viewer)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(pattern)
                    .bind(viewer)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("search active users")
    }

    pub async fn public_profile(
        &self,
        username: &str,
        viewer: Option<i64>,
    ) -> Result<Option<PublicProfile>> {
        let viewer = viewer.unwrap_or(0);
        let name = match &self.pool {
            Pool::Sqlite(_) => "$1",
            Pool::Postgres(_) => "CAST($1 AS citext)",
        };
        let sql = format!(
            "SELECT u.id, CAST(u.username AS TEXT) AS username,
                    CASE WHEN actor.id = u.id OR actor.is_admin <> 0
                         THEN CAST(u.email AS TEXT) ELSE '' END AS email,
                    (u.is_admin <> 0) AS is_admin, u.created_at
             FROM users u LEFT JOIN users actor ON actor.id = $2
                 AND actor.deleted_at = '' AND actor.retired_at = ''
             WHERE u.username = {name} AND u.deleted_at = '' AND u.retired_at = ''"
        );
        let user: Option<PublicProfileUser> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(username)
                    .bind(viewer)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(username)
                    .bind(viewer)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read public user profile")?;
        let Some(user) = user else {
            return Ok(None);
        };

        let (repositories, activity) = tokio::try_join!(
            self.profile_repositories(user.id, viewer),
            self.profile_activity(user.id, viewer)
        )?;
        let (starred, repos): (Vec<_>, Vec<_>) =
            repositories.into_iter().partition(|row| row.starred);
        Ok(Some(PublicProfile {
            user,
            repos: repos.into_iter().map(|row| row.repository).collect(),
            starred: starred.into_iter().map(|row| row.repository).collect(),
            activity,
        }))
    }

    async fn profile_repositories(&self, user: i64, viewer: i64) -> Result<Vec<ProfileRepository>> {
        let sql = format!(
            "WITH candidates AS (
                 SELECT id AS repo_id, FALSE AS starred, updated_at AS sort_at
                 FROM repos WHERE owner_id = $1
                 UNION ALL
                 SELECT repo_id, TRUE AS starred, created_at AS sort_at FROM stars WHERE user_id = $1
             )
             SELECT r.id, CAST(COALESCE(o.name, owner_user.username) AS TEXT) AS namespace,
                    r.name, r.description, r.is_private <> 0 AS is_private,
                    r.is_archived <> 0 AS is_archived, r.wiki_enabled <> 0 AS wiki_enabled,
                    r.parent_id, r.default_branch, r.updated_at, FALSE AS can_write, c.starred
             FROM candidates c JOIN repos r ON r.id = c.repo_id
             JOIN users owner_user ON owner_user.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id
             JOIN users subject ON subject.id = $1 AND subject.deleted_at = '' AND subject.retired_at = ''
             WHERE EXISTS ({VISIBLE_PROFILE_REPOSITORY})
                AND (o.id IS NOT NULL OR (r.org_id IS NULL
                    AND owner_user.deleted_at = '' AND owner_user.retired_at = ''))
             ORDER BY c.sort_at DESC, r.id DESC"
        );
        let mut rows: Vec<ProfileRepository> = match &self.pool {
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
        .context("list visible repositories on user profile")?;
        for row in &mut rows {
            row.repository.normalize_updated_at();
        }
        Ok(rows)
    }
}
