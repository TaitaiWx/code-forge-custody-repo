pub(crate) mod codeowners;
mod policy;

use anyhow::{Context, Result};
use chrono::DateTime;
use serde::Serialize;

use crate::{
    AccountCredential, Identity, PullRequest, PullRequestError, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::lock_pull_request,
    webhooks::enqueue_webhooks_in_transaction,
};

use self::policy::{review_policy, review_policy_sql, validate_head};

#[derive(Debug)]
pub enum PullRequestReviewError {
    PullRequest(PullRequestError),
    HeadChanged,
    HeadMissing,
    ExpectedHeadRequired,
    UserNotFound,
    ReviewerNotFound,
    ReviewerNotRequested,
    Unavailable(anyhow::Error),
}

impl From<PullRequestError> for PullRequestReviewError {
    fn from(error: PullRequestError) -> Self {
        Self::PullRequest(error)
    }
}

impl From<anyhow::Error> for PullRequestReviewError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for PullRequestReviewError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

#[derive(Clone, Copy)]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewVerdict {
    fn name(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::RequestChanges => "request_changes",
            Self::Comment => "comment",
        }
    }

    fn decision(self) -> Option<&'static str> {
        match self {
            Self::Approve => Some("approved"),
            Self::RequestChanges => Some("changes_requested"),
            Self::Comment => None,
        }
    }
}

pub struct ReviewCommentInput<'a> {
    pub file: &'a str,
    pub line: i64,
    pub start_line: i64,
    pub side: &'a str,
    pub body: &'a str,
}

pub struct ReviewHead<'a> {
    pub expected: &'a str,
    pub current: Option<&'a str>,
    pub targets_advertised_default: bool,
}

pub enum ReviewChange<'a> {
    Comment {
        input: ReviewCommentInput<'a>,
        source_head: Option<&'a str>,
    },
    AiComments {
        inputs: &'a [ReviewCommentInput<'a>],
        head: &'a str,
        automatic_model: Option<&'a str>,
    },
    Submit {
        verdict: ReviewVerdict,
        body: &'a str,
        head: ReviewHead<'a>,
        comments: &'a [ReviewCommentInput<'a>],
    },
    SetThread {
        file: &'a str,
        line: i64,
        side: Option<&'a str>,
        resolved: bool,
    },
    RequestReviewer(&'a str),
    RemoveReviewer(i64),
    Decide {
        verdict: ReviewVerdict,
        head: ReviewHead<'a>,
    },
    Dismiss {
        reviewer: i64,
        reason: &'a str,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum ReviewChangeResult {
    Comment(ReviewComment),
    Comments(Vec<ReviewComment>),
    Submission {
        review: SubmittedReview,
        comments: Vec<ReviewComment>,
    },
    Thread {
        affected: i64,
        resolved: bool,
    },
    Empty,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct ReviewComment {
    id: i64,
    author: String,
    file: String,
    line: i64,
    #[serde(skip_serializing_if = "is_zero")]
    start_line: i64,
    side: String,
    body: String,
    #[serde(serialize_with = "serialize_time")]
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_id: Option<i64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_optional_time"
    )]
    resolved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolved_by: Option<i64>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SubmittedReview {
    id: i64,
    pr_id: i64,
    author_id: i64,
    author: String,
    verdict: String,
    body: String,
    head_sha: String,
    submitted_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PullRequestReviewer {
    user_id: i64,
    pub username: String,
    pub state: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_optional_time"
    )]
    decided_at: Option<String>,
    #[serde(skip)]
    head_sha_when_decided: String,
    #[serde(skip_serializing_if = "is_false")]
    #[sqlx(default)]
    stale: bool,
}

#[derive(sqlx::FromRow)]
pub struct PullRequestReviewActivity {
    pub comment_count: i64,
    pub last_comment: Option<String>,
    pub last_inline_comment: Option<String>,
    pub last_review: Option<String>,
    pub last_request: Option<String>,
    pub last_decision: Option<String>,
}

impl PullRequestReviewer {
    pub fn mark_stale(&mut self, current_head: Option<&str>) {
        if self.state != "pending" && current_head != Some(self.head_sha_when_decided.as_str()) {
            "pending".clone_into(&mut self.state);
            self.decided_at = None;
            self.stale = true;
        }
    }
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn normalize_time(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.to_utc().format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|_| value.to_owned())
}

fn serialize_time<S: serde::Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&normalize_time(value))
}

fn serialize_optional_time<S: serde::Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.as_deref().map(normalize_time).serialize(serializer)
}

const COMMENT_COLUMNS: &str = "c.id, CAST(u.username AS TEXT) AS author, c.file, c.line,
    c.start_line, c.side, c.body, c.created_at, c.review_id, c.resolved_at, c.resolved_by";

macro_rules! read_reviews {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            crate::Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            crate::Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

mod suggestions;
pub use suggestions::{
    ReviewSuggestion, ReviewSuggestionError, SuggestionPublication, SuggestionReservation,
};

impl Store {
    pub async fn pull_request_review_activity(&self, pr: i64) -> Result<PullRequestReviewActivity> {
        let sql = "SELECT COUNT(*) AS comment_count, MAX(created_at) AS last_comment,
            (SELECT MAX(created_at) FROM pr_review_comments WHERE pr_id = $1) AS last_inline_comment,
            (SELECT MAX(submitted_at) FROM pr_reviews WHERE pr_id = $1) AS last_review,
            (SELECT MAX(requested_at) FROM pr_reviewers WHERE pr_id = $1) AS last_request,
            (SELECT MAX(decided_at) FROM pr_reviewers WHERE pr_id = $1) AS last_decision
            FROM pr_comments WHERE pr_id = $1";
        read_reviews!(self, sqlx::query_as(sql).bind(pr), fetch_one)
            .context("load pull request review activity")
    }

    pub async fn pull_request_review_comments(&self, id: i64) -> Result<Vec<ReviewComment>> {
        let sql = format!(
            "SELECT {COMMENT_COLUMNS} FROM pr_review_comments c JOIN users u ON u.id = c.author_id
             WHERE c.pr_id = $1 ORDER BY c.file, c.line, c.created_at, c.id"
        );
        Ok(read_reviews!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
            fetch_all
        )?)
    }

    pub async fn pull_request_reviews(&self, id: i64) -> Result<Vec<SubmittedReview>> {
        let sql = "SELECT r.id, r.pr_id, r.author_id, CAST(u.username AS TEXT) AS author,
                   r.verdict, r.body, r.head_sha, r.submitted_at
                   FROM pr_reviews r JOIN users u ON u.id = r.author_id
                   WHERE r.pr_id = $1 ORDER BY r.submitted_at, r.id";
        Ok(read_reviews!(
            self,
            sqlx::query_as(sql).bind(id),
            fetch_all
        )?)
    }

    pub async fn pull_request_reviewers(&self, id: i64) -> Result<Vec<PullRequestReviewer>> {
        let sql = "SELECT r.user_id, CAST(u.username AS TEXT) AS username, r.state,
                   r.decided_at, r.head_sha_when_decided
                   FROM pr_reviewers r JOIN users u ON u.id = r.user_id
                   WHERE r.pr_id = $1 ORDER BY u.username";
        Ok(read_reviews!(
            self,
            sqlx::query_as(sql).bind(id),
            fetch_all
        )?)
    }

    pub async fn pull_request_reviewers_check_head(
        &self,
        repo_id: i64,
        pr: &PullRequest,
        targets_advertised_default: bool,
    ) -> Result<bool> {
        let sql = review_policy_sql();
        let rows = read_reviews!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(&pr.target_branch)
                .bind(targets_advertised_default),
            fetch_all
        )?;
        let policy = review_policy(rows, pr)?;
        Ok(pr.source_repo_id.is_some() || policy.requires_head || policy.dismiss_stale)
    }

    /// The caller serializes Git ref publication with the repository queue and
    /// location locks while resolving `ReviewHead::current` and committing the review.
    pub async fn change_pull_request_review(
        &self,
        repo: &ReadableRepository,
        expected: &PullRequest,
        actor: &Identity,
        credential: AccountCredential<'_>,
        change: ReviewChange<'_>,
    ) -> Result<ReviewChangeResult, PullRequestReviewError> {
        let (mut tx, can_write) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        let pr = lock_pull_request(&mut tx, repo.id, expected.number).await?;
        if pr.id != expected.id
            || pr.source_branch != expected.source_branch
            || pr.target_branch != expected.target_branch
            || pr.source_repo_id != expected.source_repo_id
        {
            return Err(PullRequestError::Changed.into());
        }
        let timestamp = now();
        let result = match change {
            ReviewChange::Comment { input, source_head } => ReviewChangeResult::Comment(
                insert_comment(
                    &mut tx,
                    pr.id,
                    actor,
                    CommentAnchor::Head(source_head),
                    &input,
                    &timestamp,
                )
                .await?,
            ),
            ReviewChange::AiComments {
                inputs,
                head,
                automatic_model,
            } => {
                if pr.state != "open" || (automatic_model.is_some() && pr.is_draft) {
                    return Err(PullRequestError::Changed.into());
                }
                if let Some(fork_id) = pr.source_repo_id {
                    let visible: Option<i64> = storage_query!(
                        &mut tx,
                        sqlx::query_scalar(crate::repository_read::VISIBLE_REPOSITORY_BY_ID)
                            .bind(fork_id)
                            .bind(actor.id),
                        fetch_optional
                    )?;
                    if visible.is_none() {
                        return Err(PullRequestError::Forbidden.into());
                    }
                }
                let mut comments = Vec::with_capacity(inputs.len());
                for input in inputs {
                    comments.push(
                        insert_comment(
                            &mut tx,
                            pr.id,
                            actor,
                            CommentAnchor::Head(Some(head)),
                            input,
                            &timestamp,
                        )
                        .await?,
                    );
                }
                if let Some(model) = automatic_model.filter(|_| !comments.is_empty()) {
                    enqueue_webhooks_in_transaction(
                        &mut tx,
                        repo.id,
                        "pr.ai_review",
                        &serde_json::json!({
                            "pr": pr, "comments": comments.len(), "model": model,
                            "repo": {"id": repo.id, "owner": repo.namespace, "name": repo.name},
                        }),
                    )
                    .await?;
                }
                ReviewChangeResult::Comments(comments)
            }
            ReviewChange::Submit {
                verdict,
                body,
                head,
                comments,
            } => {
                let head = validate_head(&mut tx, repo.id, &pr, &head, verdict).await?;
                let (review, comments) = submit_review(
                    &mut tx,
                    repo,
                    &pr,
                    actor,
                    ReviewSubmission {
                        verdict,
                        body,
                        head: &head,
                        inputs: comments,
                    },
                    &timestamp,
                )
                .await?;
                ReviewChangeResult::Submission { review, comments }
            }
            ReviewChange::SetThread {
                file,
                line,
                side,
                resolved,
            } => {
                let resolution = resolved.then_some((timestamp.as_str(), actor.id));
                let affected = set_thread(&mut tx, pr.id, file, line, side, resolution).await?;
                ReviewChangeResult::Thread { affected, resolved }
            }
            ReviewChange::Decide { verdict, head } => {
                let head = validate_head(&mut tx, repo.id, &pr, &head, verdict).await?;
                let state = verdict.decision().context("expected a review decision")?;
                let changed: Option<i64> = storage_query!(
                    &mut tx,
                    sqlx::query_scalar("UPDATE pr_reviewers SET state = $3, decided_at = $4,
                         head_sha_when_decided = $5 WHERE pr_id = $1 AND user_id = $2 RETURNING user_id")
                        .bind(pr.id).bind(actor.id).bind(state).bind(&timestamp).bind(&head),
                    fetch_optional
                )?;
                if changed.is_none() {
                    return Err(PullRequestReviewError::ReviewerNotRequested);
                }
                crate::notifications::Event::Review
                    .notify(&mut tx, pr.id, actor.id, &timestamp)
                    .await?;
                ReviewChangeResult::Empty
            }
            change => {
                if !can_write {
                    return Err(PullRequestError::Forbidden.into());
                }
                change_reviewer(&mut tx, repo, &pr, actor, change, &timestamp).await?;
                ReviewChangeResult::Empty
            }
        };
        tx.commit().await?;
        Ok(result)
    }
}

enum CommentAnchor<'a> {
    Review(i64),
    Head(Option<&'a str>),
}

async fn insert_comment(
    tx: &mut UploadTransaction,
    pr: i64,
    actor: &Identity,
    anchor: CommentAnchor<'_>,
    input: &ReviewCommentInput<'_>,
    timestamp: &str,
) -> Result<ReviewComment> {
    let (review_id, head) = match anchor {
        CommentAnchor::Review(id) => (Some(id), ""),
        CommentAnchor::Head(head) => (None, head.unwrap_or_default()),
    };
    let id = storage_query!(
        tx,
        sqlx::query_scalar(
            "INSERT INTO pr_review_comments
          (pr_id, author_id, file, line, start_line, side, body, review_id, created_at, head_sha)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id"
        )
        .bind(pr)
        .bind(actor.id)
        .bind(input.file)
        .bind(input.line)
        .bind(input.start_line)
        .bind(input.side)
        .bind(input.body)
        .bind(review_id)
        .bind(timestamp)
        .bind(head),
        fetch_one
    )?;
    Ok(ReviewComment {
        id,
        author: actor.username.clone(),
        file: input.file.into(),
        line: input.line,
        start_line: input.start_line,
        side: input.side.into(),
        body: input.body.into(),
        created_at: timestamp.into(),
        review_id,
        resolved_at: None,
        resolved_by: None,
    })
}

struct ReviewSubmission<'a> {
    verdict: ReviewVerdict,
    body: &'a str,
    head: &'a str,
    inputs: &'a [ReviewCommentInput<'a>],
}

async fn submit_review(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    pr: &PullRequest,
    actor: &Identity,
    ReviewSubmission {
        verdict,
        body,
        head,
        inputs,
    }: ReviewSubmission<'_>,
    timestamp: &str,
) -> Result<(SubmittedReview, Vec<ReviewComment>)> {
    let name = verdict.name();
    let id: i64 = storage_query!(
        &mut *tx,
        sqlx::query_scalar(
            "INSERT INTO pr_reviews (pr_id, author_id, verdict, body, head_sha, submitted_at)
                            VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"
        )
        .bind(pr.id)
        .bind(actor.id)
        .bind(name)
        .bind(body)
        .bind(head)
        .bind(timestamp),
        fetch_one
    )?;
    let mut comments = Vec::with_capacity(inputs.len());
    for input in inputs {
        comments.push(
            insert_comment(
                tx,
                pr.id,
                actor,
                CommentAnchor::Review(id),
                input,
                timestamp,
            )
            .await?,
        );
    }
    if let Some(decision) = verdict.decision() {
        storage_query!(
            &mut *tx,
            sqlx::query("INSERT INTO pr_reviewers (pr_id, user_id, state, requested_at, decided_at, head_sha_when_decided)
                        VALUES ($1, $2, $3, $4, $4, $5) ON CONFLICT (pr_id, user_id) DO UPDATE SET
                        state = excluded.state, decided_at = excluded.decided_at, head_sha_when_decided = excluded.head_sha_when_decided")
                .bind(pr.id).bind(actor.id).bind(decision).bind(timestamp).bind(head),
            execute
        )?;
    }
    crate::notifications::Event::Review
        .notify(tx, pr.id, actor.id, timestamp)
        .await?;
    enqueue_webhooks_in_transaction(tx, repo.id, "pr.review.submitted", &serde_json::json!({
        "pr": pr, "review_id": id, "verdict": name, "reviewer": actor.username,
        "comment_ct": comments.len(), "repo": {"id": repo.id, "owner": repo.namespace, "name": repo.name}
    })).await?;
    let review = SubmittedReview {
        id,
        pr_id: pr.id,
        author_id: actor.id,
        author: actor.username.clone(),
        verdict: name.into(),
        body: body.into(),
        head_sha: head.into(),
        submitted_at: timestamp.into(),
    };
    Ok((review, comments))
}

async fn set_thread(
    tx: &mut UploadTransaction,
    pr: i64,
    file: &str,
    line: i64,
    side: Option<&str>,
    resolution: Option<(&str, i64)>,
) -> Result<i64> {
    let (time, actor) = resolution.unzip();
    let affected: Vec<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "UPDATE pr_review_comments SET resolved_at = $4, resolved_by = $5
                            WHERE pr_id = $1 AND file = $2 AND line = $3
                                AND (CAST($6 AS TEXT) IS NULL OR side = $6)
                                AND (($4 IS NULL) <> (resolved_at IS NULL)) RETURNING id"
        )
        .bind(pr)
        .bind(file)
        .bind(line)
        .bind(time)
        .bind(actor)
        .bind(side),
        fetch_all
    )?;
    Ok(i64::try_from(affected.len())?)
}

async fn change_reviewer(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    pr: &PullRequest,
    actor: &Identity,
    change: ReviewChange<'_>,
    timestamp: &str,
) -> Result<(), PullRequestReviewError> {
    match change {
        ReviewChange::RequestReviewer(username) => {
            let reviewer = eligible_reviewer(tx, repo.id, username).await?;
            let affected: Option<i64> = storage_query!(
                &mut *tx,
                sqlx::query_scalar("INSERT INTO pr_reviewers (pr_id, user_id, state, requested_at)
                                    VALUES ($1, $2, 'pending', $3) ON CONFLICT DO NOTHING RETURNING user_id")
                    .bind(pr.id).bind(reviewer).bind(timestamp),
                fetch_optional
            )?;
            if affected.is_some() {
                storage_query!(
                    tx,
                    sqlx::query("INSERT INTO notifications (user_id, repo_id, kind, summary, url, created_at, mail_due_ms)
                                 VALUES ($1, $2, 'review_requested', $3, $4, $5, 0)")
                        .bind(reviewer).bind(repo.id).bind(format!("Review requested on PR #{}: {}", pr.number, pr.title))
                        .bind(format!("/{}/{}/prs/{}", repo.namespace, repo.name, pr.number)).bind(timestamp),
                    execute
                )?;
            }
        }
        ReviewChange::RemoveReviewer(reviewer) => {
            let removed: Option<i64> = storage_query!(
                tx,
                sqlx::query_scalar(
                    "DELETE FROM pr_reviewers WHERE pr_id = $1 AND user_id = $2 RETURNING user_id"
                )
                .bind(pr.id)
                .bind(reviewer),
                fetch_optional
            )?;
            if removed.is_none() {
                return Err(PullRequestReviewError::ReviewerNotFound);
            }
        }
        ReviewChange::Dismiss { reviewer, reason } => {
            let sql = tx.locking_sql("", " FOR UPDATE");
            let sql =
                format!("SELECT state FROM pr_reviewers WHERE pr_id = $1 AND user_id = $2{sql}");
            let previous: Option<String> = storage_query!(
                &mut *tx,
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(pr.id)
                    .bind(reviewer),
                fetch_optional
            )?;
            let previous = previous.ok_or(PullRequestReviewError::ReviewerNotFound)?;
            storage_query!(
                &mut *tx,
                sqlx::query("UPDATE pr_reviewers SET state = 'pending', decided_at = NULL, head_sha_when_decided = ''
                             WHERE pr_id = $1 AND user_id = $2").bind(pr.id).bind(reviewer),
                execute
            )?;
            storage_query!(
                &mut *tx,
                sqlx::query("INSERT INTO pr_review_dismissals
                    (pr_id, reviewer_id, dismissed_by, previous_state, reason, dismissed_at) VALUES ($1, $2, $3, $4, $5, $6)")
                    .bind(pr.id).bind(reviewer).bind(actor.id).bind(previous).bind(reason).bind(timestamp),
                execute
            )?;
            enqueue_webhooks_in_transaction(tx, repo.id, "pr.review.dismissed", &serde_json::json!({
                "pr": pr, "reviewer": reviewer, "dismissed_by": actor.username, "reason": reason,
                "repo": {"id": repo.id, "owner": repo.namespace, "name": repo.name}
            })).await?;
        }
        _ => unreachable!("other review changes are handled by the caller"),
    }
    Ok(())
}

async fn eligible_reviewer(
    tx: &mut UploadTransaction,
    repo: i64,
    name: &str,
) -> Result<i64, PullRequestReviewError> {
    let name_match = tx.locking_sql("u.username = $2", "u.username = CAST($2 AS citext)");
    let lock = tx.locking_sql("", " FOR SHARE OF u");
    let sql = format!("SELECT u.id FROM users u JOIN repos r ON r.id = $1
        WHERE {name_match} AND u.id > 0 AND u.deleted_at = '' AND u.retired_at = ''
        AND (r.is_private = 0 OR u.is_admin <> 0 OR (r.org_id IS NULL AND u.id = r.owner_id)
             OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = r.org_id AND m.user_id = u.id)
             OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = r.id AND c.user_id = u.id)){lock}");
    let id = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(repo)
            .bind(name),
        fetch_optional
    )?;
    id.ok_or(PullRequestReviewError::UserNotFound)
}
