use anyhow::{Context, Result};
use serde_json::json;

use crate::{
    AccountCredential, CiRequestContext, Identity, MergeStorageAdmission, PipelineControlError,
    ReadableRepository, SecretProtectionMode, Store, TagProtectionAccess, TagProtectionRule,
    account_credentials::lock_account_credential,
    lfs_write::{UploadTransaction, storage_query},
    push_policy::quarantined_write_policy_matches,
    repository_protections::audit_repository_change,
};

pub(crate) const TAG_ACCESS_RULES: &str =
    "SELECT pattern, allowed_to_create FROM tag_protections WHERE repo_id = $1";

#[derive(Clone, Copy)]
pub struct TagPermissions {
    pub protected: bool,
    pub can_delete: bool,
}

impl TagPermissions {
    fn from_access(access: Option<TagProtectionAccess>, can_admin: bool) -> Self {
        Self {
            protected: access.is_some(),
            can_delete: can_admin && tag_allows_writer(access, can_admin),
        }
    }
}

pub fn tag_permissions(rules: &[TagProtectionRule], name: &str, can_admin: bool) -> TagPermissions {
    let pairs = rules
        .iter()
        .map(|rule| (rule.pattern.as_str(), rule.allowed_to_create.as_str()));
    TagPermissions::from_access(effective_tag_access(pairs, name), can_admin)
}

#[derive(Clone, Copy)]
pub enum TagWrite {
    Create,
    Delete,
}

pub struct TagWritePolicy {
    pub secret_mode: SecretProtectionMode,
    pub storage: MergeStorageAdmission,
}

#[derive(Debug)]
pub enum TagWriteError {
    Repository(PipelineControlError),
    CredentialChanged,
    Archived,
    AdminOnly,
    PolicyChanged,
}

impl From<PipelineControlError> for TagWriteError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for TagWriteError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}

/// Keeps the repository and credential locked until Git publication returns.
pub struct TagWriteReservation<'a> {
    tx: UploadTransaction,
    tag: &'a str,
    write: TagWrite,
    permissions: TagPermissions,
}

impl TagWriteReservation<'_> {
    pub fn permissions(&self) -> TagPermissions {
        self.permissions
    }

    pub async fn finish(
        mut self,
        repository: &ReadableRepository,
        request: &CiRequestContext<'_>,
        object_id: &str,
    ) -> Result<()> {
        let action = match self.write {
            TagWrite::Create => "tag.create",
            TagWrite::Delete => "tag.delete",
        };
        audit_repository_change(
            &mut self.tx,
            repository,
            request,
            action,
            json!({"tag": self.tag, "object_id": object_id, "protected": self.permissions.protected}),
        )
        .await?;
        self.tx.commit().await.context("finish tag write")
    }
}

impl Store {
    pub async fn preflight_tag_write(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        write: TagWrite,
        tag: &str,
    ) -> Result<(), TagWriteError> {
        self.begin_tag_write(repository, actor, credential, write, tag)
            .await?
            .tx
            .commit()
            .await
            .context("finish checking tag write access")?;
        Ok(())
    }

    /// Recheck creation's scan and quota admission under the final write lock.
    pub async fn reserve_tag_write<'a>(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        write: TagWrite,
        tag: &'a str,
        policy: Option<TagWritePolicy>,
    ) -> Result<TagWriteReservation<'a>, TagWriteError> {
        let mut reservation = self
            .begin_tag_write(repository, actor, credential, write, tag)
            .await?;
        if let TagWrite::Create = write {
            let policy = policy.ok_or(TagWriteError::PolicyChanged)?;
            if !quarantined_write_policy_matches(
                &mut reservation.tx,
                repository.id,
                policy.secret_mode,
                policy.storage,
            )
            .await?
            {
                return Err(TagWriteError::PolicyChanged);
            }
        }
        Ok(reservation)
    }

    async fn begin_tag_write<'a>(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        write: TagWrite,
        tag: &'a str,
    ) -> Result<TagWriteReservation<'a>, TagWriteError> {
        let (mut tx, can_admin) = self
            .begin_repository_change(repository, actor, true, false)
            .await?;
        let archived: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT is_archived <> 0 FROM repos WHERE id = $1")
                .bind(repository.id),
            fetch_one
        )
        .context("check repository archive state")?;
        if archived {
            return Err(TagWriteError::Archived);
        }
        if matches!(write, TagWrite::Delete) && !can_admin {
            return Err(TagWriteError::AdminOnly);
        }
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(TagWriteError::CredentialChanged);
        }
        let access = check_tag_write_access(&mut tx, repository.id, tag, can_admin).await?;
        Ok(TagWriteReservation {
            tx,
            tag,
            write,
            permissions: TagPermissions::from_access(access, can_admin),
        })
    }
}

pub(crate) async fn check_tag_write_access(
    tx: &mut UploadTransaction,
    repository_id: i64,
    tag: &str,
    can_admin: bool,
) -> Result<Option<TagProtectionAccess>, PipelineControlError> {
    let rules: Vec<(String, String)> = storage_query!(
        tx,
        sqlx::query_as(TAG_ACCESS_RULES).bind(repository_id),
        fetch_all
    )
    .map_err(|error| PipelineControlError::TagPolicyUnavailable(error.into()))?;
    let pairs = rules
        .iter()
        .map(|(pattern, access)| (pattern.as_str(), access.as_str()));
    let access = effective_tag_access(pairs, tag);
    if !tag_allows_writer(access, can_admin) {
        return Err(PipelineControlError::ProtectedTag);
    }
    Ok(access)
}

pub(crate) fn effective_tag_access<'a>(
    rules: impl Iterator<Item = (&'a str, &'a str)>,
    tag: &str,
) -> Option<TagProtectionAccess> {
    use TagProtectionAccess::*;
    let mut access = None;
    for (pattern, allowed) in rules {
        if !tag_pattern_matches(pattern, tag) {
            continue;
        }
        match TagProtectionAccess::parse(allowed) {
            Some(Writers) => {
                access.get_or_insert(Writers);
            }
            Some(Administrators) => access = Some(Administrators),
            Some(Nobody) | None => return Some(Nobody),
        }
    }
    access
}

pub(crate) fn tag_allows_writer(access: Option<TagProtectionAccess>, can_admin: bool) -> bool {
    match access {
        Some(TagProtectionAccess::Administrators) => can_admin,
        Some(TagProtectionAccess::Nobody) => false,
        Some(TagProtectionAccess::Writers) | None => true,
    }
}

fn tag_pattern_matches(pattern: &str, tag: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(last) = parts.next_back() else {
        return first == tag;
    };
    // Tag wildcards can span '/'. Everything except '*' is literal.
    let Some(mut middle) = tag
        .strip_prefix(first)
        .and_then(|tag| tag.strip_suffix(last))
    else {
        return false;
    };
    for part in parts {
        let Some((_, rest)) = middle.split_once(part) else {
            return false;
        };
        middle = rest;
    }
    true
}
