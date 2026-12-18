use anyhow::Result;

use crate::{
    discussion_notifications::CAN_READ_DISCUSSION,
    lfs_write::{UploadTransaction, storage_query},
};

const MERGE: &str = "SELECT repo_id,author_id AS direct_id,'pr.merged' AS kind,
    'Merged PR #' || number || ': ' || title AS summary, '/prs/' || number AS path";

pub(crate) enum Event {
    Pipeline,
    Push,
    Deployment,
    Review,
    Merge,
    Issue,
}

impl Event {
    pub(crate) fn merge_update(update: &'static str) -> sqlx::AssertSqlSafe<String> {
        let notify = Self::insert(&format!("{MERGE} FROM merged"), "", "0");
        sqlx::AssertSqlSafe(format!(
            "WITH merged AS ({update}), notified AS ({notify}) SELECT * FROM merged"
        ))
    }

    pub(crate) fn sql(self) -> sqlx::AssertSqlSafe<String> {
        let assignee = if matches!(self, Self::Issue) {
            "UNION SELECT assignee_id FROM issues WHERE id=$1 AND assignee_id IS NOT NULL"
        } else {
            ""
        };
        let source = match self {
            Self::Push => "SELECT repo_id,NULL AS direct_id,'push' AS kind,
               'Repository push' AS summary, '' AS path FROM activity_log WHERE id=$1",
            Self::Pipeline => "SELECT repo_id, NULL AS direct_id, 'ci.' || status AS kind,
               'Pipeline #' || id || ' · ' || ref || ' · ' || status AS summary, '/pipelines/' || id AS path
               FROM pipelines WHERE id=$1 AND status IN ('success','failure')",
            Self::Deployment => "SELECT repo_id,triggered_by AS direct_id,'deployment.' || state AS kind,
               'Deployment #' || id || ' · ' || environment_name || ' · ' || state AS summary, '/deployments' AS path
               FROM deployments WHERE id=$1 AND state IN ('failed','success')",
            Self::Review => "SELECT repo_id,author_id AS direct_id,'pr.reviewed' AS kind,
               'Review on PR #' || number || ': ' || title AS summary, '/prs/' || number AS path
               FROM pull_requests WHERE id=$1",
            Self::Merge => &format!("{MERGE} FROM pull_requests WHERE id=$1 AND state='merged'"),
            Self::Issue => "SELECT repo_id,author_id AS direct_id,
               CASE WHEN state='closed' THEN 'issue.closed' ELSE 'issue.reopened' END AS kind,
               'Issue #' || number || ' · ' || state || ': ' || title AS summary, '/issues/' || number AS path
               FROM issues WHERE id=$1",
        };
        sqlx::AssertSqlSafe(Self::insert(source, assignee, "$2"))
    }

    fn insert(source: &str, assignee: &str, actor: &str) -> String {
        format!(
            "WITH event AS ({source}), recipients(id) AS (
                SELECT w.user_id FROM watches w JOIN event e ON e.repo_id=w.repo_id
                UNION SELECT CAST(direct_id AS BIGINT) FROM event WHERE direct_id IS NOT NULL
                {assignee}
             )
             INSERT INTO notifications(user_id,repo_id,kind,summary,url,created_at,mail_due_ms)
             SELECT u.id, r.id, e.kind, e.summary, '/' || replace(COALESCE(o.path,CAST(owner.username AS TEXT)),'/','%2F') || '/' || r.name || e.path, $3, 0
             FROM event e JOIN repos r ON r.id=e.repo_id JOIN users owner ON owner.id=r.owner_id
             LEFT JOIN orgs o ON o.id=r.org_id CROSS JOIN recipients t JOIN users u ON u.id=t.id
             WHERE r.deleted_at='' AND u.id<>{actor} AND {CAN_READ_DISCUSSION}
               AND (e.kind <> 'push' OR EXISTS(SELECT 1 FROM notif_prefs p WHERE p.user_id=u.id AND p.push<>0))"
        )
    }

    pub(crate) async fn notify(
        self,
        tx: &mut UploadTransaction,
        id: i64,
        actor: i64,
        at: &str,
    ) -> Result<()> {
        storage_query!(
            tx,
            sqlx::query(self.sql()).bind(id).bind(actor).bind(at),
            execute
        )?;
        Ok(())
    }
}
