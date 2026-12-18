use crate::{
    Identity, ReadableRepository,
    lfs_write::{MAINTENANCE_MESSAGE, UploadTransaction, storage_query},
};

#[derive(Clone, Copy)]
pub(crate) enum RepositoryLock {
    Shared,
    Exclusive,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ChangeScope {
    id: i64,
    owner_id: i64,
    org_id: Option<i64>,
    namespace: String,
    name: String,
    default_branch: String,
    actor_id: Option<i64>,
    actor_name: Option<String>,
    site_admin: bool,
    pub private: bool,
    pub archived: bool,
    pub maintenance: Option<String>,
}

impl ChangeScope {
    pub fn matches(&self, repo: &ReadableRepository) -> bool {
        self.id == repo.id
            && self.namespace == repo.namespace
            && self.name == repo.name
            && self.default_branch == repo.default_branch
    }

    pub fn active(&self, actor: &Identity) -> bool {
        self.actor_id == Some(actor.id)
            && self.actor_name.as_deref() == Some(actor.username.as_str())
    }

    pub async fn grants(
        &self,
        tx: &mut UploadTransaction,
        actor: &Identity,
    ) -> Result<Option<ChangeGrant>, sqlx::Error> {
        if !self.active(actor) {
            return Ok(None);
        }
        if self.site_admin || (self.org_id.is_none() && self.owner_id == actor.id) {
            return Ok(Some(ChangeGrant::Admin));
        }
        let lock = tx.locking_sql("", " FOR SHARE");
        let sql = format!(
            "WITH membership AS (
                SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2 AND role <> ''{lock}
            )
            SELECT role, CASE WHEN role IS NULL OR role NOT IN ('owner', 'admin', 'member') THEN
                (SELECT perm FROM repo_collaborators WHERE repo_id = $3 AND user_id = $2{lock})
                END
            FROM (SELECT (SELECT role FROM membership) AS role) AS scope"
        );
        let (member, collaborator): (Option<String>, Option<String>) = storage_query!(
            tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(self.org_id)
                .bind(actor.id)
                .bind(self.id),
            fetch_one
        )?;
        Ok(match (member.as_deref(), collaborator.as_deref()) {
            (Some("owner" | "admin"), _) => Some(ChangeGrant::Admin),
            (Some("member"), _) | (_, Some("write" | "admin")) => Some(ChangeGrant::Write),
            (Some(_), _) | (_, Some(_)) => Some(ChangeGrant::Read),
            _ => None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeGrant {
    Admin,
    Write,
    Read,
}

impl UploadTransaction {
    pub(crate) async fn change_scope(
        &mut self,
        repo_id: i64,
        actor: &Identity,
        lock: Option<RepositoryLock>,
    ) -> Result<Option<ChangeScope>, sqlx::Error> {
        let repo_lock = self.locking_sql(
            "",
            match lock {
                Some(RepositoryLock::Shared) => " FOR SHARE OF r",
                Some(RepositoryLock::Exclusive) => " FOR NO KEY UPDATE OF r",
                None => "",
            },
        );
        let actor_lock = self.locking_sql("", " FOR SHARE");
        let sql = format!(
            "WITH target AS (
                SELECT r.id, r.owner_id, r.org_id, r.name, r.default_branch,
                    r.is_private <> 0 AS private, r.is_archived <> 0 AS archived,
                    CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace
                FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
                WHERE r.id = $1 AND r.deleted_at = ''{repo_lock}
            ), actor AS (
                SELECT id AS actor_id, CAST(username AS TEXT) AS actor_name, is_admin <> 0 AS site_admin
                FROM users WHERE id = $2 AND id > 0 AND deleted_at = '' AND retired_at = ''
                    AND EXISTS (SELECT 1 FROM target){actor_lock}
            )
            SELECT target.*, actor.actor_id, actor.actor_name, COALESCE(actor.site_admin, FALSE) AS site_admin,
                CASE WHEN NOT actor.site_admin THEN ({MAINTENANCE_MESSAGE}) END AS maintenance
            FROM target LEFT JOIN actor ON TRUE"
        );
        storage_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor.id),
            fetch_optional
        )
    }
}
