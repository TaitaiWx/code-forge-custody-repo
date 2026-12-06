use anyhow::{Context, Result};

use crate::{
    Identity, Pool, ReadableRepository, Store,
    lfs_write::{UploadTransaction, storage_query},
};

const CAN_READ_DISCUSSION: &str = "u.id > 0 AND u.deleted_at = '' AND u.retired_at = ''
    AND (r.is_private = 0 OR u.is_admin <> 0 OR (r.org_id IS NULL AND u.id = r.owner_id)
         OR EXISTS (SELECT 1 FROM org_members m
             WHERE m.org_id = r.org_id AND m.user_id = u.id AND m.role <> '')
         OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = r.id AND c.user_id = u.id))";

pub(crate) enum CommentDiscussion {
    Issue(i64),
    PullRequest(i64),
}

pub(crate) async fn notify_comment_mentions(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    actor: &Identity,
    discussion: CommentDiscussion,
    body: &str,
    mentions: &[String],
    at: &str,
) -> Result<Vec<i64>> {
    if mentions.is_empty() {
        return Ok(Vec::new());
    }
    let (kind, page, number) = match discussion {
        CommentDiscussion::Issue(number) => ("issue", "issues", number),
        CommentDiscussion::PullRequest(number) => ("PR", "prs", number),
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
        "WITH names(name) AS ({recipients})
         INSERT INTO notifications (user_id, repo_id, kind, summary, url, created_at)
         SELECT DISTINCT u.id, r.id, 'mention', CAST($3 AS TEXT), CAST($4 AS TEXT), CAST($5 AS TEXT)
         FROM repos r CROSS JOIN names JOIN users u ON u.username = {username}
         WHERE r.id = $1 AND u.id <> $2 AND {CAN_READ_DISCUSSION}
         RETURNING id"
    );
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(repo.id)
            .bind(actor.id)
            .bind(summary)
            .bind(path)
            .bind(at)
            .bind(serde_json::to_string(mentions)?),
        fetch_all
    )
    .context("record discussion mentions")
}

impl Store {
    /// Read the address and content together after checking both accounts' current access.
    pub async fn mention_email(
        &self,
        notification_id: i64,
        author_id: i64,
    ) -> Result<Option<(String, String, String)>> {
        // The two eligible users must be the recipient and the comment author.
        let sql = format!(
            "SELECT CAST(recipient.email AS TEXT), n.summary, n.url
             FROM notifications n
             JOIN repos r ON r.id = n.repo_id AND r.deleted_at = ''
             JOIN users recipient ON recipient.id = n.user_id
             WHERE n.id = $1 AND n.kind = 'mention' AND recipient.email <> ''
               AND (SELECT COUNT(*) FROM users u
                    WHERE u.id IN (n.user_id, $2) AND {CAN_READ_DISCUSSION}) = 2"
        );
        macro_rules! fetch {
            ($pool:ident) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(notification_id)
                    .bind(author_id)
                    .fetch_optional($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("read mention email")
    }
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
