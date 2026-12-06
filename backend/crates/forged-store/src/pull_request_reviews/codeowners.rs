use anyhow::{Context, Result};

use crate::{
    PullRequest, ReadableRepository,
    discussion_notifications::discussion_path,
    lfs_write::{UploadTransaction, storage_query},
    push_policy::APPROVAL_SCOPE,
};

pub(crate) const CODEOWNER_GROUP_SCOPE: &str = "scope(id) AS (
    SELECT id FROM approval_groups WHERE parent_id IS NULL
    UNION SELECT o.id FROM orgs o JOIN scope s ON o.parent_id = s.id
)";

pub(crate) const CODEOWNER_WRITE_ACCESS: &str = "u.deleted_at = '' AND u.retired_at = ''
    AND (u.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = u.id)
        OR m.role IN ('owner','admin','member') OR c.perm IN ('admin','write'))";

pub(crate) async fn request_reviews(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    pr: &PullRequest,
    principals: &[String],
    at: &str,
) -> Result<()> {
    if principals.is_empty() {
        return Ok(());
    }
    let names = tx.locking_sql(
        "SELECT value FROM json_each($3)",
        "SELECT jsonb_array_elements_text(CAST($3 AS jsonb))",
    );
    let username = tx.locking_sql("n.name", "CAST(n.name AS citext)");
    let sql = format!(
        "{APPROVAL_SCOPE}, {CODEOWNER_GROUP_SCOPE}, names(name) AS ({names}), recipients(id) AS (
            SELECT u.id FROM names n JOIN users u ON u.username = {username}
            WHERE n.name NOT LIKE '%/%'
            UNION
            SELECT m.user_id FROM names n JOIN orgs o ON o.path = n.name
                JOIN scope s ON s.id = o.id JOIN org_members m ON m.org_id = o.id
            WHERE n.name LIKE '%/%'
        ) INSERT INTO pr_reviewers (pr_id, user_id, state, requested_at, required_by_codeowners)
        SELECT p.id, u.id, 'pending', CAST($4 AS TEXT), 1
        FROM recipients x JOIN users u ON u.id = x.id
        JOIN pull_requests p ON p.id = $2 JOIN repos r ON r.id = p.repo_id
        LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = u.id
        LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = u.id
        WHERE r.id = $1 AND u.id <> p.author_id AND {CODEOWNER_WRITE_ACCESS}
        ORDER BY u.id
        ON CONFLICT (pr_id, user_id) DO UPDATE SET required_by_codeowners = 1
            WHERE pr_reviewers.required_by_codeowners = 0
        RETURNING user_id"
    );
    let requested: Vec<i64> = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(repo.id)
            .bind(pr.id)
            .bind(serde_json::to_string(principals)?)
            .bind(at),
        fetch_all
    )
    .context("request CODEOWNERS reviews")?;
    if requested.is_empty() {
        return Ok(());
    }

    let recipients = tx.locking_sql(
        "SELECT value FROM json_each($2)",
        "SELECT jsonb_array_elements_text(CAST($2 AS jsonb))",
    );
    let sql = format!(
        "WITH recipients(id) AS ({recipients})
        INSERT INTO notifications (user_id, repo_id, kind, summary, url, created_at)
        SELECT CAST(id AS BIGINT), CAST($1 AS BIGINT), 'review_requested',
            CAST($3 AS TEXT), CAST($4 AS TEXT), CAST($5 AS TEXT) FROM recipients"
    );
    storage_query!(
        tx,
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(repo.id)
            .bind(serde_json::to_string(&requested)?)
            .bind(format!("CODEOWNERS: review requested on {}", pr.title))
            .bind(discussion_path(repo, "prs", pr.number))
            .bind(at),
        execute
    )
    .context("notify CODEOWNERS reviewers")?;
    Ok(())
}
