use serde_json::{Value, json};

use crate::{
    AccountCredential, CiRequestContext, Identity, Store,
    account_credentials::lock_account_credential,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    catalog::{account_namespace_conflict, now},
    lfs_write::{UploadTransaction, storage_query},
};

use super::{
    OrganizationError, OrganizationLookup, OrganizationPermission, OrganizationRecord, authorize,
    find_organization, organization_root,
};

pub struct OrganizationEditor<'a> {
    pub(super) tx: UploadTransaction,
    pub(super) org: OrganizationRecord,
    actor: Identity,
    ip: &'a str,
    user_agent: &'a str,
}

impl Store {
    pub async fn create_organization(
        &self,
        name: &str,
        description: &str,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
    ) -> Result<OrganizationRecord, OrganizationError> {
        let mut tx = self.begin_storage_transaction().await?;
        let actor = write_actor(&mut tx, request.actor.id, credential).await?;
        let org = insert_organization(&mut tx, name.trim(), description, actor.id, None).await?;
        audit(
            &mut tx,
            &org,
            &actor,
            request.ip,
            request.user_agent,
            "org.create",
            json!({"name": org.name}),
        )
        .await?;
        tx.commit().await?;
        Ok(org)
    }

    pub async fn begin_organization_edit<'a>(
        &self,
        lookup: OrganizationLookup<'_>,
        expected_root: i64,
        permission: OrganizationPermission,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'a>,
    ) -> Result<OrganizationEditor<'a>, OrganizationError> {
        let mut tx = self.begin_storage_transaction().await?;
        let org = find_organization(&mut tx, lookup, true).await?;
        if organization_root(&mut tx, org.id).await? != expected_root {
            return Err(OrganizationError::ScopeChanged);
        }
        let actor = write_actor(&mut tx, request.actor.id, credential).await?;
        authorize(&mut tx, org.id, actor.id, actor.is_admin, permission).await?;
        Ok(OrganizationEditor {
            tx,
            org,
            actor,
            ip: request.ip,
            user_agent: request.user_agent,
        })
    }
}

impl OrganizationEditor<'_> {
    pub async fn create_subgroup(
        mut self,
        name: &str,
        description: &str,
    ) -> Result<OrganizationRecord, OrganizationError> {
        let child = insert_organization(
            &mut self.tx,
            name,
            description,
            self.actor.id,
            Some(&self.org),
        )
        .await?;
        audit(
            &mut self.tx,
            &child,
            &self.actor,
            self.ip,
            self.user_agent,
            "org.subgroup.create",
            json!({"parent_id": self.org.id, "path": child.path}),
        )
        .await?;
        self.tx.commit().await?;
        Ok(child)
    }

    pub async fn update_description(
        mut self,
        description: &str,
    ) -> Result<OrganizationRecord, OrganizationError> {
        validate_description(description)?;
        let timestamp = now();
        storage_query!(
            &mut self.tx,
            sqlx::query("UPDATE orgs SET description = $1, updated_at = $2 WHERE id = $3")
                .bind(description)
                .bind(&timestamp)
                .bind(self.org.id),
            execute
        )?;
        self.org.description = description.to_owned();
        self.org.updated_at = timestamp;
        self.audit("org.update", json!({"name": self.org.name}))
            .await?;
        self.tx.commit().await?;
        Ok(self.org)
    }

    pub async fn change_member(
        mut self,
        username: &str,
        role: Option<&str>,
    ) -> Result<(), OrganizationError> {
        if username.is_empty() || username.contains('\0') {
            return Err(OrganizationError::UserNotFound);
        }
        let match_name = self.tx.locking_sql("$1", "CAST($1 AS citext)");
        let lock = self.tx.locking_sql("", " FOR KEY SHARE");
        let sql = format!(
            "SELECT id, CAST(username AS TEXT), (deleted_at = '' AND retired_at = '')
             FROM users WHERE username = {match_name}{lock}"
        );
        let (user, username, active): (i64, String, bool) = storage_query!(
            &mut self.tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(username),
            fetch_optional
        )?
        .ok_or(OrganizationError::UserNotFound)?;
        if role.is_some() && !active {
            return Err(OrganizationError::UserNotFound);
        }
        let previous: Option<String> = storage_query!(
            &mut self.tx,
            sqlx::query_scalar("SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2")
                .bind(self.org.id)
                .bind(user),
            fetch_optional
        )?;
        let role = role.map(|value| match value {
            "owner" | "admin" => value,
            _ => "member",
        });
        let action = if let Some(role) = role {
            if previous.as_deref() == Some(role) {
                self.tx.commit().await?;
                return Ok(());
            }
            storage_query!(
                &mut self.tx,
                sqlx::query(
                    "INSERT INTO org_members (org_id, user_id, role, created_at)
                             VALUES ($1, $2, $3, $4)
                             ON CONFLICT (org_id, user_id) DO UPDATE SET role = excluded.role"
                )
                .bind(self.org.id)
                .bind(user)
                .bind(role)
                .bind(now()),
                execute
            )?;
            if previous.is_some() {
                "org.member.update"
            } else {
                "org.member.add"
            }
        } else {
            if previous.is_none() {
                return Err(OrganizationError::NoMembership);
            }
            storage_query!(
                &mut self.tx,
                sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = $2")
                    .bind(self.org.id)
                    .bind(user),
                execute
            )?;
            "org.member.remove"
        };
        self.audit(action, json!({
            "user_id": user, "username": username,
            "previous_role": previous.as_deref().unwrap_or_default(), "role": role.unwrap_or_default(),
        })).await?;
        self.tx.commit().await?;
        Ok(())
    }

    pub(super) async fn audit(
        &mut self,
        action: &str,
        detail: Value,
    ) -> Result<(), OrganizationError> {
        audit(
            &mut self.tx,
            &self.org,
            &self.actor,
            self.ip,
            self.user_agent,
            action,
            detail,
        )
        .await
    }
}

async fn write_actor(
    tx: &mut UploadTransaction,
    actor_id: i64,
    credential: AccountCredential<'_>,
) -> Result<Identity, OrganizationError> {
    // The transaction already holds the site's account lifecycle lock. This
    // row lock guards the user key without blocking an ordinary login update.
    let lock = tx.locking_sql("", " FOR KEY SHARE OF u");
    let sql = format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND {ACTIVE_USER}{lock}");
    let actor: Identity = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(actor_id),
        fetch_optional
    )?
    .ok_or(OrganizationError::Unauthorized)?;
    if !lock_account_credential(tx, actor.id, credential).await? {
        return Err(OrganizationError::Unauthorized);
    }
    let maintenance: bool = storage_query!(
        tx,
        sqlx::query_scalar("SELECT maintenance <> 0 FROM site_settings WHERE id = 1"),
        fetch_one
    )?;
    if maintenance && !actor.is_admin {
        return Err(OrganizationError::Maintenance);
    }
    Ok(actor)
}

async fn insert_organization(
    tx: &mut UploadTransaction,
    name: &str,
    description: &str,
    creator: i64,
    parent: Option<&OrganizationRecord>,
) -> Result<OrganizationRecord, OrganizationError> {
    if name.is_empty()
        || name.len() > 39
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(OrganizationError::Invalid("invalid organization name"));
    }
    validate_description(description)?;
    let path = parent.map_or_else(
        || name.to_owned(),
        |parent| format!("{}/{name}", parent.path),
    );
    let parent_id = parent.map(|parent| parent.id);
    let timestamp = now();
    let id: i64 = storage_query!(
        &mut *tx,
        sqlx::query_scalar(
            "INSERT INTO orgs (name, path, description, creator_id, parent_id, created_at, updated_at)
             VALUES ($1, $1, $2, $3, $4, $5, $5) ON CONFLICT DO NOTHING RETURNING id"
        ).bind(&path).bind(description).bind(creator).bind(parent_id).bind(&timestamp),
        fetch_optional
    ).map_err(|error| {
        if account_namespace_conflict(&error) {
            OrganizationError::NameTaken
        } else { error.into() }
    })?.ok_or(OrganizationError::NameTaken)?;
    storage_query!(
        &mut *tx,
        sqlx::query("INSERT INTO org_members (org_id, user_id, role, created_at) VALUES ($1, $2, 'owner', $3)")
            .bind(id).bind(creator).bind(&timestamp),
        execute
    )?;
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
                     VALUES (NULL, $1, 'org.created', $2, $3)"
        )
        .bind(creator)
        .bind(json!({"name": path}).to_string())
        .bind(&timestamp),
        execute
    )?;
    Ok(OrganizationRecord {
        id,
        name: path.clone(),
        description: description.into(),
        creator_id: creator,
        created_at: timestamp.clone(),
        updated_at: timestamp,
        parent_id,
        path,
    })
}

fn validate_description(description: &str) -> Result<(), OrganizationError> {
    if description.contains('\0') {
        return Err(OrganizationError::Invalid(
            "invalid organization description",
        ));
    }
    Ok(())
}

async fn audit(
    tx: &mut UploadTransaction,
    org: &OrganizationRecord,
    actor: &Identity,
    ip: &str,
    user_agent: &str,
    action: &str,
    detail: Value,
) -> Result<(), OrganizationError> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
             VALUES ($1, $2, $3, $4, 'org', $5, $6, $7, $8, $9)"
        ).bind(now()).bind(actor.id).bind(&actor.username).bind(action)
         .bind(org.id).bind(&org.name).bind(ip).bind(user_agent).bind(detail.to_string()),
        execute
    )?;
    Ok(())
}
