use anyhow::{Context, Result};

use crate::{
    PullRequest, PullRequestError,
    lfs_write::{UploadTransaction, storage_query},
    push_policy::{APPROVAL_SCOPE, branch_pattern_matches},
};

use super::{PullRequestReviewError, ReviewHead, ReviewVerdict};

#[derive(sqlx::FromRow)]
pub(super) struct ReviewPolicyRow {
    pattern: Option<String>,
    codeowners: bool,
    required: bool,
    dismiss_stale: bool,
    inherited: bool,
    queue: bool,
}

pub(super) struct ReviewPolicy {
    pub(super) requires_head: bool,
    pub(super) dismiss_stale: bool,
}

pub(super) fn review_policy_sql() -> String {
    format!("{APPROVAL_SCOPE}
        SELECT p.pattern, COALESCE(p.require_codeowner_review <> 0, FALSE) AS codeowners,
            COALESCE(p.required_approvals > 0, FALSE) AS required,
            COALESCE(p.dismiss_stale_on_push <> 0, FALSE) AS dismiss_stale,
            EXISTS (SELECT 1 FROM approval_groups g JOIN group_merge_approvals a ON a.org_id = g.id
                WHERE a.required_approvals > 0 AND (a.branch = $2
                    OR (a.branch = '' AND (t.default_branch = $2 OR $3)))) AS inherited,
            EXISTS (SELECT 1 FROM merge_queue_settings q WHERE q.repo_id = t.id AND q.branch = $2 AND q.workflow <> '') AS queue
        FROM target t LEFT JOIN branch_protections p ON p.repo_id = t.id ORDER BY p.pattern")
}

pub(super) fn review_policy(rows: Vec<ReviewPolicyRow>, pr: &PullRequest) -> Result<ReviewPolicy> {
    let first = rows
        .first()
        .context("current review policy is unavailable")?;
    let mut matches = rows.iter().filter(|row| {
        row.pattern
            .as_deref()
            .is_some_and(|pattern| branch_pattern_matches(pattern, &pr.target_branch))
    });
    let legacy = matches.next();
    let requires_head = first.inherited
        || (first.queue && pr.source_repo_id.is_some())
        || legacy.is_some_and(|row| row.codeowners || row.required)
        || matches.any(|row| row.codeowners || row.required);
    Ok(ReviewPolicy {
        requires_head,
        dismiss_stale: legacy.is_some_and(|row| row.dismiss_stale),
    })
}

pub(super) async fn validate_head(
    tx: &mut UploadTransaction,
    repo_id: i64,
    pr: &PullRequest,
    head: &ReviewHead<'_>,
    verdict: ReviewVerdict,
) -> Result<String, PullRequestReviewError> {
    if verdict.decision().is_some() {
        if pr.state != "open" {
            return Err(PullRequestError::InvalidState.into());
        }
        if head.expected.is_empty() {
            let sql = review_policy_sql();
            let rows = storage_query!(
                tx,
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo_id)
                    .bind(&pr.target_branch)
                    .bind(head.targets_advertised_default),
                fetch_all
            )?;
            if review_policy(rows, pr)?.requires_head {
                return Err(PullRequestReviewError::ExpectedHeadRequired);
            }
        }
        if head.current.is_none() {
            return Err(PullRequestReviewError::HeadMissing);
        }
    }
    if !head.expected.is_empty() && head.current != Some(head.expected) {
        return Err(PullRequestReviewError::HeadChanged);
    }
    Ok(head.current.unwrap_or_default().into())
}
