use anyhow::{Context, Result};

use crate::{
    AccountCredential, Identity, MergeStorageAdmission, PipelineControlError, ReadableRepository,
    SecretProtectionMode, Store,
    account_credentials::lock_account_credential,
    lfs_write::{UploadTransaction, storage_query},
    push_policy::{
        APPROVAL_SCOPE, DirectBranchWrite, authorize_direct_branch_write,
        quarantined_write_policy_matches,
    },
};

pub struct BranchWritePolicy<'a> {
    pub branch: &'a str,
    pub advertised_default: bool,
    pub approval_root: Option<i64>,
    pub secret_mode: SecretProtectionMode,
    pub storage: MergeStorageAdmission,
}

#[derive(Debug)]
pub enum BranchWriteError {
    Repository(PipelineControlError),
    CredentialChanged,
    PolicyChanged,
    RequiresQueue,
    RequiresReview(&'static str),
    DefaultBranchGoverned,
    Unavailable(anyhow::Error),
}

impl From<PipelineControlError> for BranchWriteError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for BranchWriteError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

pub struct BranchWriteReservation(pub(crate) UploadTransaction);

impl BranchWriteReservation {
    pub async fn finish(self) -> Result<()> {
        self.0
            .commit()
            .await
            .context("finish branch write reservation")
    }
}

impl Store {
    pub async fn preflight_initial_branch(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        branch: &str,
        approval_root: Option<i64>,
    ) -> Result<(), BranchWriteError> {
        let (mut tx, can_admin) = self.begin_reviewable_repository_change(repo, actor).await?;
        check_initial_default(&mut tx, repo, branch).await?;
        verify_branch_target(&mut tx, repo.id, branch, true, approval_root, can_admin).await?;
        tx.commit()
            .await
            .context("finish initial branch policy check")?;
        Ok(())
    }

    pub async fn reserve_initial_branch(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        policy: BranchWritePolicy<'_>,
    ) -> Result<BranchWriteReservation, BranchWriteError> {
        let (mut tx, can_admin) = self.begin_reviewable_repository_change(repo, actor).await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(BranchWriteError::CredentialChanged);
        }
        check_initial_default(&mut tx, repo, policy.branch).await?;
        verify_branch_write_kind(&mut tx, repo.id, &policy, can_admin).await?;
        Ok(BranchWriteReservation(tx))
    }

    pub async fn preflight_branch_write(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        branch: &str,
        advertised_default: bool,
        approval_root: Option<i64>,
    ) -> Result<(), BranchWriteError> {
        let (mut tx, _) = self.begin_reviewable_repository_change(repo, actor).await?;
        verify_branch_target(
            &mut tx,
            repo.id,
            branch,
            advertised_default,
            approval_root,
            false,
        )
        .await?;
        tx.commit().await.context("finish branch policy check")?;
        Ok(())
    }

    pub async fn reserve_branch_write(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        policy: BranchWritePolicy<'_>,
    ) -> Result<BranchWriteReservation, BranchWriteError> {
        let (mut tx, _) = self.begin_reviewable_repository_change(repo, actor).await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(BranchWriteError::CredentialChanged);
        }
        verify_branch_write(&mut tx, repo.id, &policy).await?;
        Ok(BranchWriteReservation(tx))
    }
}

async fn check_initial_default(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    branch: &str,
) -> Result<(), BranchWriteError> {
    if branch != repo.default_branch && initial_default_is_governed(tx, repo.id).await? {
        return Err(BranchWriteError::DefaultBranchGoverned);
    }
    Ok(())
}

pub(crate) async fn initial_default_is_governed(
    tx: &mut UploadTransaction,
    repo: i64,
) -> Result<bool> {
    let sql = format!(
        "{APPROVAL_SCOPE} SELECT EXISTS (
            SELECT 1 FROM approval_groups g JOIN group_merge_approvals p ON p.org_id = g.id
            WHERE p.branch = ''
        )"
    );
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(repo),
        fetch_one
    )
    .context("check default branch organization policy")
}

pub(crate) async fn verify_branch_write(
    tx: &mut UploadTransaction,
    repo: i64,
    policy: &BranchWritePolicy<'_>,
) -> Result<(), BranchWriteError> {
    verify_branch_write_kind(tx, repo, policy, false).await
}

pub(crate) async fn verify_branch_write_kind(
    tx: &mut UploadTransaction,
    repo: i64,
    policy: &BranchWritePolicy<'_>,
    creating_as_admin: bool,
) -> Result<(), BranchWriteError> {
    verify_branch_target(
        tx,
        repo,
        policy.branch,
        policy.advertised_default,
        policy.approval_root,
        creating_as_admin,
    )
    .await?;
    if !quarantined_write_policy_matches(tx, repo, policy.secret_mode, policy.storage).await? {
        return Err(BranchWriteError::PolicyChanged);
    }
    Ok(())
}

pub(crate) async fn verify_branch_target(
    tx: &mut UploadTransaction,
    repo: i64,
    branch: &str,
    advertised_default: bool,
    approval_root: Option<i64>,
    creating_as_admin: bool,
) -> Result<(), BranchWriteError> {
    match authorize_direct_branch_write(
        tx,
        repo,
        branch,
        advertised_default,
        approval_root,
        creating_as_admin,
    )
    .await?
    {
        Some(DirectBranchWrite::Allow) => Ok(()),
        Some(DirectBranchWrite::RequiresQueue) => Err(BranchWriteError::RequiresQueue),
        Some(DirectBranchWrite::RequiresReview(message)) => {
            Err(BranchWriteError::RequiresReview(message))
        }
        None => Err(BranchWriteError::PolicyChanged),
    }
}
