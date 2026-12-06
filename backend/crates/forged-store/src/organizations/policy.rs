use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    SecretProtectionMode,
    lfs_write::{UploadTransaction, storage_query},
};

use super::{
    LINEAGE, OrganizationEditor, OrganizationError, OrganizationLookup, OrganizationPermission,
    OrganizationReader, authorize, find_organization,
};

#[derive(Default, Serialize, Deserialize, sqlx::FromRow)]
#[serde(default)]
pub struct OrganizationPolicySettings {
    require_2fa: bool,
    require_sso: bool,
    allow_public_repos: bool,
    allow_repo_creation: bool,
    default_repo_visibility: String,
    allow_outside_collabs: bool,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct OrganizationPolicy {
    org_id: i64,
    #[serde(flatten)]
    #[sqlx(flatten)]
    settings: OrganizationPolicySettings,
}

#[derive(Serialize)]
pub struct GroupSecretProtection {
    mode: SecretProtectionMode,
    inherited_minimum: SecretProtectionMode,
    effective_mode: SecretProtectionMode,
    editable: bool,
}

#[derive(Serialize)]
pub struct GroupApprovals {
    group_id: i64,
    editable: bool,
    rules: Vec<GroupApprovalRule>,
}

#[derive(Serialize, sqlx::FromRow)]
struct GroupApprovalRule {
    group_id: i64,
    group: String,
    branch: String,
    required_approvals: i64,
}

impl OrganizationReader {
    pub async fn policy(mut self, name: &str) -> Result<OrganizationPolicy, OrganizationError> {
        let org = find_organization(&mut self.tx, OrganizationLookup::Name(name), false).await?;
        authorize(
            &mut self.tx,
            org.id,
            self.actor,
            self.site_admin,
            OrganizationPermission::DirectMember,
        )
        .await?;
        let policy = storage_query!(
            &mut self.tx,
            sqlx::query_as("SELECT id AS org_id, require_2fa <> 0 AS require_2fa,
                                   require_sso <> 0 AS require_sso, allow_public_repos <> 0 AS allow_public_repos,
                                   allow_repo_creation <> 0 AS allow_repo_creation, default_repo_visibility,
                                   allow_outside_collabs <> 0 AS allow_outside_collabs FROM orgs WHERE id = $1")
                .bind(org.id),
            fetch_one
        )?;
        self.tx.commit().await?;
        Ok(policy)
    }

    pub async fn secret_protection(
        mut self,
        path: &str,
    ) -> Result<GroupSecretProtection, OrganizationError> {
        let org = find_organization(&mut self.tx, OrganizationLookup::Path(path), false).await?;
        let editable = authorize(
            &mut self.tx,
            org.id,
            self.actor,
            self.site_admin,
            OrganizationPermission::InheritedMember,
        )
        .await?;
        let policy = secret_protection(&mut self.tx, org.id, editable).await?;
        self.tx.commit().await?;
        Ok(policy)
    }

    pub async fn merge_approvals(
        mut self,
        path: &str,
    ) -> Result<GroupApprovals, OrganizationError> {
        let org = find_organization(&mut self.tx, OrganizationLookup::Path(path), false).await?;
        let editable = authorize(
            &mut self.tx,
            org.id,
            self.actor,
            self.site_admin,
            OrganizationPermission::InheritedMember,
        )
        .await?;
        let policy = group_approvals(&mut self.tx, org.id, editable).await?;
        self.tx.commit().await?;
        Ok(policy)
    }
}

impl OrganizationEditor<'_> {
    pub async fn update_policy(
        mut self,
        mut settings: OrganizationPolicySettings,
    ) -> Result<(), OrganizationError> {
        if !matches!(
            settings.default_repo_visibility.as_str(),
            "private" | "public"
        ) {
            settings.default_repo_visibility = "private".into();
        }
        storage_query!(
            &mut self.tx,
            sqlx::query("UPDATE orgs SET require_2fa = $1, require_sso = $2, allow_public_repos = $3,
                         allow_repo_creation = $4, default_repo_visibility = $5, allow_outside_collabs = $6
                         WHERE id = $7")
                .bind(i64::from(settings.require_2fa)).bind(i64::from(settings.require_sso))
                .bind(i64::from(settings.allow_public_repos)).bind(i64::from(settings.allow_repo_creation))
                .bind(&settings.default_repo_visibility).bind(i64::from(settings.allow_outside_collabs))
                .bind(self.org.id),
            execute
        )?;
        self.audit("org.policy.update", json!(settings)).await?;
        self.tx.commit().await?;
        Ok(())
    }

    pub async fn set_secret_protection(
        mut self,
        mode: SecretProtectionMode,
    ) -> Result<GroupSecretProtection, OrganizationError> {
        storage_query!(
            &mut self.tx,
            sqlx::query("UPDATE orgs SET secret_protection_mode = $1 WHERE id = $2")
                .bind(mode.as_str())
                .bind(self.org.id),
            execute
        )?;
        self.audit("org.secret_protection.configure", json!({"mode": mode}))
            .await?;
        let policy = secret_protection(&mut self.tx, self.org.id, true).await?;
        self.tx.commit().await?;
        Ok(policy)
    }

    pub async fn set_merge_approval(
        mut self,
        branch: &str,
        minimum: i64,
    ) -> Result<GroupApprovals, OrganizationError> {
        if !(0..=100).contains(&minimum) || branch.contains('\0') {
            return Err(OrganizationError::Invalid("invalid group approval rule"));
        }
        if minimum == 0 {
            storage_query!(
                &mut self.tx,
                sqlx::query("DELETE FROM group_merge_approvals WHERE org_id = $1 AND branch = $2")
                    .bind(self.org.id)
                    .bind(branch),
                execute
            )?;
        } else {
            storage_query!(
                &mut self.tx,
                sqlx::query("INSERT INTO group_merge_approvals (org_id, branch, required_approvals)
                             VALUES ($1, $2, $3)
                             ON CONFLICT (org_id, branch) DO UPDATE SET required_approvals = excluded.required_approvals")
                    .bind(self.org.id).bind(branch).bind(minimum),
                execute
            )?;
        }
        self.audit(
            "org.merge_approvals.configure",
            json!({"branch": branch, "required_approvals": minimum}),
        )
        .await?;
        let policy = group_approvals(&mut self.tx, self.org.id, true).await?;
        self.tx.commit().await?;
        Ok(policy)
    }
}

async fn secret_protection(
    tx: &mut UploadTransaction,
    id: i64,
    editable: bool,
) -> Result<GroupSecretProtection, OrganizationError> {
    let sql = format!(
        "{LINEAGE} SELECT o.secret_protection_mode, COALESCE(
             (SELECT p.secret_protection_mode FROM lineage g JOIN orgs p ON p.id = g.id WHERE g.id <> o.id
              ORDER BY CASE p.secret_protection_mode WHEN 'block' THEN 2 WHEN 'monitor' THEN 1 ELSE 0 END DESC LIMIT 1),
             'disabled'
         ) FROM orgs o WHERE o.id = $1"
    );
    let (local, inherited): (String, String) = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_one
    )?;
    let mode = SecretProtectionMode::parse(&local)?;
    let inherited_minimum = SecretProtectionMode::parse(&inherited)?;
    Ok(GroupSecretProtection {
        mode,
        inherited_minimum,
        effective_mode: mode.max(inherited_minimum),
        editable,
    })
}

async fn group_approvals(
    tx: &mut UploadTransaction,
    id: i64,
    editable: bool,
) -> Result<GroupApprovals, OrganizationError> {
    let sql = format!(
        "{LINEAGE} SELECT o.id AS group_id, CAST(o.name AS TEXT) AS \"group\", p.branch,
                          CAST(p.required_approvals AS BIGINT) AS required_approvals
         FROM lineage g JOIN orgs o ON o.id = g.id JOIN group_merge_approvals p ON p.org_id = g.id
         ORDER BY p.branch, o.name"
    );
    let rules = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_all
    )?;
    Ok(GroupApprovals {
        group_id: id,
        editable,
        rules,
    })
}
