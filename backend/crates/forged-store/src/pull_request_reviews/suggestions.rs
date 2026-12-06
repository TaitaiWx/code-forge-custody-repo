use anyhow::{Context, Result};
use serde_json::json;

use crate::{
    AccountCredential, BranchWriteError, BranchWritePolicy, CiRequestContext,
    MergeStorageAdmission, PullRequest, PullRequestError, ReadableRepository, SecretProtectionMode,
    Store,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::lock_pull_request,
    repository_branch_write::verify_branch_write,
    repository_protections::audit_repository_change,
};

const SELECT_SUGGESTION: &str = "SELECT c.id, CAST(u.username AS TEXT) AS author,
    c.file, c.line, c.side, c.body, COALESCE(NULLIF(c.head_sha, ''), NULLIF(r.head_sha, '')) AS reviewed_head
    FROM pr_review_comments c JOIN pull_requests p ON p.id = c.pr_id
    JOIN users u ON u.id = c.author_id
    LEFT JOIN pr_reviews r ON r.id = c.review_id AND r.pr_id = c.pr_id
    WHERE p.repo_id = $1 AND p.id = $2 AND c.id = $3";

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct ReviewSuggestion {
    pub id: i64,
    pub author: String,
    pub file: String,
    pub line: i64,
    pub side: String,
    pub body: String,
    pub reviewed_head: Option<String>,
}

pub struct SuggestionPublication<'a> {
    pub pull: &'a PullRequest,
    pub comment: &'a ReviewSuggestion,
    pub advertised_default: bool,
    pub approval_root: Option<i64>,
    pub commit: &'a str,
    pub secret_mode: SecretProtectionMode,
    pub storage: MergeStorageAdmission,
}

#[derive(Debug)]
pub enum ReviewSuggestionError {
    PullRequest(PullRequestError),
    Branch(BranchWriteError),
    SourceChanged,
    Forbidden,
    Unavailable(anyhow::Error),
}

impl From<PullRequestError> for ReviewSuggestionError {
    fn from(error: PullRequestError) -> Self {
        Self::PullRequest(error)
    }
}

impl From<BranchWriteError> for ReviewSuggestionError {
    fn from(error: BranchWriteError) -> Self {
        Self::Branch(error)
    }
}

impl From<anyhow::Error> for ReviewSuggestionError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

pub struct SuggestionReservation(UploadTransaction);

impl SuggestionReservation {
    pub async fn finish(self) -> Result<()> {
        self.0.commit().await.context("commit suggestion audit")
    }
}

impl Store {
    pub async fn review_suggestion(
        &self,
        repo: i64,
        pr: i64,
        comment: i64,
    ) -> Result<Option<ReviewSuggestion>> {
        read_reviews!(
            self,
            sqlx::query_as(SELECT_SUGGESTION)
                .bind(repo)
                .bind(pr)
                .bind(comment),
            fetch_optional
        )
        .context("load pull request suggestion")
    }

    /// Keeps repository, account, comment and policy authorization in force
    /// through the compare-and-swap on the source branch.
    pub async fn reserve_review_suggestion(
        &self,
        repo: &ReadableRepository,
        credential: AccountCredential<'_>,
        actor: &CiRequestContext<'_>,
        publication: SuggestionPublication<'_>,
    ) -> Result<SuggestionReservation, ReviewSuggestionError> {
        let (mut tx, writable) = self
            .begin_pull_request_change(repo, actor.actor, credential)
            .await?;
        if !writable {
            return Err(ReviewSuggestionError::Forbidden);
        }
        let observed = publication.pull;
        let pull = lock_pull_request(&mut tx, repo.id, observed.number).await?;
        if pull.id != observed.id
            || pull.source_branch != observed.source_branch
            || pull.source_repo_id.is_some()
            || pull.source_branch.starts_with("refs/")
        {
            return Err(ReviewSuggestionError::SourceChanged);
        }
        let lock = tx.locking_sql("", " FOR SHARE OF c, u");
        let sql = format!("{SELECT_SUGGESTION}{lock}");
        let comment: Option<ReviewSuggestion> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(pull.id)
                .bind(publication.comment.id),
            fetch_optional
        )
        .context("lock pull request suggestion")?;
        if comment.as_ref() != Some(publication.comment) {
            return Err(ReviewSuggestionError::SourceChanged);
        }
        verify_branch_write(
            &mut tx,
            repo.id,
            &BranchWritePolicy {
                branch: &pull.source_branch,
                advertised_default: publication.advertised_default,
                approval_root: publication.approval_root,
                secret_mode: publication.secret_mode,
                storage: publication.storage,
            },
        )
        .await?;
        audit_repository_change(
            &mut tx,
            repo,
            actor,
            "pr.suggestion.apply",
            json!({
                "pr": pull.number,
                "comment_id": publication.comment.id,
                "file": publication.comment.file,
                "line": publication.comment.line,
                "sha": publication.commit,
            }),
        )
        .await?;
        Ok(SuggestionReservation(tx))
    }
}
