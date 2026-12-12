use chrono::SecondsFormat;
use serde::{Serialize, Serializer};

use crate::{
    AccountCredential, Pool, ReadableRepository, Store,
    account_credentials::read_account_credential,
    lfs_write::{UploadTransaction, storage_query},
    repository_creation::check_organization_creator,
    repository_read::VISIBLE_ORGANIZATION_REPOSITORY,
};

use super::{
    ORG_COLUMNS, OrganizationError, OrganizationLookup, OrganizationPermission, OrganizationRecord,
    authorize, find_organization, is_manager, organization_root, role, timestamp,
};

pub struct OrganizationReader {
    pub(super) tx: UploadTransaction,
    pub(super) actor: i64,
    pub(super) site_admin: bool,
}

pub struct OrganizationDetails {
    pub org: OrganizationRecord,
    pub members: Vec<OrganizationMember>,
    pub repos: Vec<ReadableRepository>,
    pub permissions: GroupPermissions,
}

#[derive(Serialize)]
pub struct GroupPermissions {
    create_repository: bool,
    create_subgroup: bool,
    manage_members: bool,
    read_governance: bool,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct OrganizationMember {
    #[serde(skip)]
    user_id: i64,
    username: String,
    role: String,
    #[serde(serialize_with = "serialize_joined_at")]
    joined_at: String,
}

fn serialize_joined_at<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&timestamp(value, SecondsFormat::Secs))
}

impl Store {
    pub async fn begin_organization_read(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<OrganizationReader, OrganizationError> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let site_admin = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT is_admin <> 0 FROM users WHERE id = $1 AND deleted_at = '' AND retired_at = ''"
            ).bind(actor),
            fetch_optional
        )?.ok_or(OrganizationError::Unauthorized)?;
        if !read_account_credential(&mut tx, actor, credential).await? {
            return Err(OrganizationError::Unauthorized);
        }
        Ok(OrganizationReader {
            tx,
            actor,
            site_admin,
        })
    }
}

impl OrganizationReader {
    pub async fn resolve(
        mut self,
        lookup: OrganizationLookup<'_>,
    ) -> Result<OrganizationRecord, OrganizationError> {
        let org = find_organization(&mut self.tx, lookup, false).await?;
        self.tx.commit().await?;
        Ok(org)
    }

    pub async fn subgroups(
        mut self,
        path: &str,
    ) -> Result<Vec<OrganizationRecord>, OrganizationError> {
        let parent = find_organization(&mut self.tx, OrganizationLookup::Path(path), false).await?;
        let sql =
            format!("SELECT {ORG_COLUMNS} FROM orgs o WHERE o.parent_id = $1 ORDER BY o.path");
        let rows = storage_query!(
            &mut self.tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(parent.id),
            fetch_all
        )?;
        self.tx.commit().await?;
        Ok(rows)
    }

    pub async fn mine(mut self) -> Result<Vec<OrganizationRecord>, OrganizationError> {
        let sql = format!(
            "SELECT {ORG_COLUMNS} FROM orgs o JOIN org_members m ON m.org_id = o.id
                           WHERE m.user_id = $1 ORDER BY o.name"
        );
        let rows = storage_query!(
            &mut self.tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(self.actor),
            fetch_all
        )?;
        self.tx.commit().await?;
        Ok(rows)
    }

    pub async fn details(mut self, name: &str) -> Result<OrganizationDetails, OrganizationError> {
        let org = find_organization(&mut self.tx, OrganizationLookup::Name(name), false).await?;
        let members: Vec<OrganizationMember> = storage_query!(
            &mut self.tx,
            sqlx::query_as(
                "SELECT u.id AS user_id, CAST(u.username AS TEXT) AS username, m.role, m.created_at AS joined_at
                 FROM org_members m JOIN users u ON u.id = m.user_id
                 WHERE m.org_id = $1
                 ORDER BY CASE m.role WHEN 'owner' THEN 1 WHEN 'admin' THEN 2 ELSE 3 END, u.username"
            ).bind(org.id),
            fetch_all
        )?;
        let sql = format!(
            "SELECT repo.id, repo.org_id, CAST(o.name AS TEXT) AS namespace, repo.name, repo.description,
                    repo.is_private <> 0 AS is_private, repo.is_archived <> 0 AS is_archived,
                    repo.wiki_enabled <> 0 AS wiki_enabled, repo.parent_id, repo.default_branch,
                    repo.updated_at, FALSE AS can_write
             FROM repos repo JOIN orgs o ON o.id = repo.org_id
             WHERE repo.org_id = $1 AND EXISTS ({VISIBLE_ORGANIZATION_REPOSITORY})
             ORDER BY repo.updated_at DESC, repo.id DESC"
        );
        let mut repos: Vec<ReadableRepository> = storage_query!(
            &mut self.tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(org.id)
                .bind(self.actor),
            fetch_all
        )?;
        for repo in &mut repos {
            repo.normalize_updated_at();
        }
        let direct_role = members
            .iter()
            .find(|member| member.user_id == self.actor)
            .map(|member| member.role.as_str());
        let inherited_role = if direct_role.is_none() && org.parent_id.is_some() {
            role(&mut self.tx, org.id, self.actor, true).await?
        } else {
            None
        };
        let effective_role = direct_role.or(inherited_role.as_deref());
        let allows_creation = if direct_role == Some("member") {
            storage_query!(
                &mut self.tx,
                sqlx::query_scalar("SELECT allow_repo_creation <> 0 FROM orgs WHERE id = $1")
                    .bind(org.id),
                fetch_one
            )?
        } else {
            false
        };
        let permissions = GroupPermissions {
            create_repository: check_organization_creator(direct_role, allows_creation).is_ok(),
            create_subgroup: self.site_admin || is_manager(effective_role),
            manage_members: self.site_admin || is_manager(direct_role),
            read_governance: self.site_admin || effective_role.is_some(),
        };
        self.tx.commit().await?;
        Ok(OrganizationDetails {
            org,
            members,
            repos,
            permissions,
        })
    }

    pub async fn edit_root(
        mut self,
        lookup: OrganizationLookup<'_>,
        permission: OrganizationPermission,
    ) -> Result<i64, OrganizationError> {
        let org = find_organization(&mut self.tx, lookup, false).await?;
        authorize(
            &mut self.tx,
            org.id,
            self.actor,
            self.site_admin,
            permission,
        )
        .await?;
        let root = organization_root(&mut self.tx, org.id).await?;
        self.tx.commit().await?;
        Ok(root)
    }
}
