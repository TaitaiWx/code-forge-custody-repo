use anyhow::{Context, Result};

use crate::{
    Identity, ReadableRepository,
    lfs_write::{UploadTransaction, storage_query},
};

pub(crate) const CAN_WRITE_DISCUSSION: &str = "u.deleted_at = '' AND u.retired_at = ''
    AND (u.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = u.id)
        OR m.role IN ('owner','admin','member') OR c.perm IN ('admin','write'))";

pub(crate) const CAN_READ_DISCUSSION: &str = "u.id > 0 AND u.deleted_at = '' AND u.retired_at = ''
    AND (r.is_private = 0 OR u.is_admin <> 0 OR (r.org_id IS NULL AND u.id = r.owner_id)
         OR EXISTS (SELECT 1 FROM org_members m
             WHERE m.org_id = r.org_id AND m.user_id = u.id AND m.role <> '')
         OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = r.id AND c.user_id = u.id))";

pub(crate) enum CommentDiscussion {
    Issue(i64),
    PullRequest(i64),
}

pub(crate) async fn notify_comment(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    actor: &Identity,
    discussion: CommentDiscussion,
    body: &str,
    mentions: &[String],
    at: &str,
) -> Result<()> {
    let (kind, page, number, subscribers) = match discussion {
        CommentDiscussion::Issue(number) => (
            "issue",
            "issues",
            number,
            "SELECT author_id FROM issues WHERE repo_id=$1 AND number=$7 UNION SELECT assignee_id FROM issues WHERE repo_id=$1 AND number=$7",
        ),
        CommentDiscussion::PullRequest(number) => (
            "PR",
            "prs",
            number,
            "SELECT author_id FROM pull_requests WHERE repo_id=$1 AND number=$7",
        ),
    };
    let mut chars = body.chars();
    let mut excerpt: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        excerpt.push('…');
    }
    let summary = format!(
        "{} commented on {kind} #{number}: {excerpt}",
        actor.username
    );
    let path = discussion_path(repo, page, number);
    let recipients = tx.locking_sql(
        "SELECT value FROM json_each($6)",
        "SELECT jsonb_array_elements_text(CAST($6 AS jsonb))",
    );
    let username = tx.locking_sql("names.name", "CAST(names.name AS citext)");
    let sql = format!(
        "WITH names(name) AS ({recipients}), mentioned(id) AS (
            SELECT u.id FROM names JOIN users u ON u.username={username}
         ), interested(id) AS (
            SELECT id FROM mentioned UNION SELECT user_id FROM watches WHERE repo_id=$1 UNION {subscribers}
         )
         INSERT INTO notifications (user_id, repo_id, kind, summary, url, created_at, mail_due_ms, mail_actor_id)
         SELECT u.id, r.id, CASE WHEN u.id IN (SELECT id FROM mentioned) THEN 'mention' ELSE $8 END, CAST($3 AS TEXT), CAST($4 AS TEXT), CAST($5 AS TEXT), 0, $2
         FROM repos r CROSS JOIN interested i JOIN users u ON u.id=i.id
         WHERE r.id = $1 AND u.id <> $2 AND {CAN_READ_DISCUSSION}"
    );
    storage_query!(
        tx,
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(repo.id)
            .bind(actor.id)
            .bind(summary)
            .bind(path)
            .bind(at)
            .bind(serde_json::to_string(mentions)?)
            .bind(number)
            .bind(if page == "issues" {
                "issue.comment"
            } else {
                "pr.comment"
            }),
        execute
    )
    .context("record comment notifications")
}

pub(crate) fn discussion_path(repo: &ReadableRepository, page: &str, number: i64) -> String {
    let mut url = url::Url::parse("https://forge.invalid/").expect("valid base URL");
    let number = number.to_string();
    url.path_segments_mut()
        .expect("URL supports path segments")
        .pop_if_empty()
        .extend([
            repo.namespace.as_str(),
            repo.name.as_str(),
            page,
            number.as_str(),
        ]);
    url.path().to_owned()
}
