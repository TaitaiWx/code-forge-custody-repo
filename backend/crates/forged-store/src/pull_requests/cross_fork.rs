use anyhow::{Context, Result};
use serde_json::json;

use crate::{
    AccountCredential, CiRequestContext, ReadableRepository, SecretProtectionMode, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_request_reviews::codeowners::request_reviews,
    push_policy::admit_git_storage_in,
    push_secrets::REPOSITORY_POLICY,
};

use super::{
    NewPullRequest, PullRequest, PullRequestError,
    lifecycle::{emit_lifecycle, next_pull_request_number, notify_watchers},
    lock_pull_request,
};

#[derive(Debug)]
pub enum CrossForkError {
    PullRequest(PullRequestError),
    Unrelated,
    SourceForbidden,
    PrivateDestination,
    Changed,
    Quota,
    Unavailable(anyhow::Error),
}

impl From<PullRequestError> for CrossForkError {
    fn from(error: PullRequestError) -> Self {
        Self::PullRequest(error)
    }
}

impl From<anyhow::Error> for CrossForkError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for CrossForkError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

pub enum CrossForkChange<'a> {
    Create(NewPullRequest<'a>),
    Refresh(&'a PullRequest),
}

pub struct CrossForkSnapshot<'a> {
    pub source_branch: &'a str,
    pub reference: &'a str,
    pub head: &'a str,
    pub staged_size: i64,
    pub secret_mode: SecretProtectionMode,
    pub codeowners: &'a [String],
}

pub struct CrossForkReservation {
    tx: UploadTransaction,
    request: PullRequest,
}

impl CrossForkReservation {
    pub async fn finish(self) -> Result<PullRequest> {
        self.tx
            .commit()
            .await
            .context("commit cross-fork pull request")?;
        Ok(self.request)
    }
}

const LINEAGE: &str = "WITH RECURSIVE ancestry(origin, id, depth) AS (
    SELECT id, id, 0 FROM repos WHERE id IN ($1, $2)
    UNION ALL
    SELECT a.origin, p.id, a.depth + 1 FROM ancestry a JOIN repos r ON r.id = a.id
        JOIN repos p ON p.id = r.parent_id WHERE a.depth < 3
) SELECT a.origin, r.id, a.depth FROM ancestry a JOIN repos r ON r.id = a.id
    ORDER BY r.id, a.origin, a.depth";

impl Store {
    /// Early rejection avoids staging objects from repositories that cannot
    /// contribute to each other; the reservation repeats this under locks.
    pub async fn shares_fork_lineage(&self, target: i64, source: i64) -> Result<bool> {
        use crate::Pool;
        if target == source {
            return Ok(false);
        }
        let rows = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(LINEAGE)
                    .bind(target)
                    .bind(source)
                    .fetch_all(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(LINEAGE)
                    .bind(target)
                    .bind(source)
                    .fetch_all(pool)
                    .await?
            }
        };
        Ok(same_lineage(rows, target, source))
    }

    /// Stage metadata and hold real ACL, tenant storage and policy locks while
    /// the application creates the private Git reference.
    pub async fn reserve_cross_fork_pull_request(
        &self,
        target: &ReadableRepository,
        source: &ReadableRepository,
        actor: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        snapshot: CrossForkSnapshot<'_>,
        change: CrossForkChange<'_>,
    ) -> Result<CrossForkReservation, CrossForkError> {
        let (mut tx, target_writer) = self
            .begin_pull_request_change(target, actor.actor, credential)
            .await?;
        let refresh = matches!(&change, CrossForkChange::Refresh(_));
        verify_source(
            &mut tx,
            target,
            source,
            actor.actor.id,
            target_writer,
            refresh,
        )
        .await?;

        let trailing = tx.locking_sql("", " FOR SHARE OF r");
        let sql = format!("{LINEAGE}{trailing}");
        let lineage = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(target.id)
                .bind(source.id),
            fetch_all
        )?;
        if !same_lineage(lineage, target.id, source.id) {
            return Err(CrossForkError::Unrelated);
        }
        if !admit_git_storage_in(&mut tx, target.id, snapshot.staged_size).await? {
            return Err(CrossForkError::Quota);
        }
        verify_secret_mode(&mut tx, target.id, snapshot.secret_mode).await?;

        let at = now();
        let (request, action, details) = match change {
            CrossForkChange::Create(new) => {
                if new.source_branch != snapshot.reference {
                    return Err(CrossForkError::Changed);
                }
                let number = next_pull_request_number(&mut tx, target.id).await?;
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "INSERT INTO pull_requests
                    (repo_id, number, title, description, source_branch, target_branch,
                     state, author_id, created_at, updated_at, is_draft, source_repo_id)
                     VALUES ($1,$2,$3,$4,$5,$6,'open',$7,$8,$8,$9,$10)"
                    )
                    .bind(target.id)
                    .bind(number)
                    .bind(new.title)
                    .bind(new.description)
                    .bind(snapshot.reference)
                    .bind(new.target_branch)
                    .bind(actor.actor.id)
                    .bind(&at)
                    .bind(i64::from(new.is_draft))
                    .bind(source.id),
                    execute
                )?;
                let pr = lock_pull_request(&mut tx, target.id, number).await?;
                emit_lifecycle(&mut tx, target, &pr, actor.actor, "pr.opened", &at).await?;
                notify_watchers(&mut tx, target, &pr, actor.actor, &at).await?;
                let detail = json!({
                    "source": format!("{}/{}:{}", source.namespace, source.name, snapshot.source_branch),
                    "target": pr.target_branch,
                    "pr_number": pr.number,
                });
                (pr, "pr.cross_fork_open", detail)
            }
            CrossForkChange::Refresh(observed) => {
                let current = lock_pull_request(&mut tx, target.id, observed.number).await?;
                if current.id != observed.id
                    || current.source_repo_id != Some(source.id)
                    || current.source_branch != observed.source_branch
                    || current.target_branch != observed.target_branch
                    || current.state != "open"
                {
                    return Err(CrossForkError::Changed);
                }
                let updated: Option<i64> = storage_query!(&mut tx, sqlx::query_scalar("UPDATE pull_requests
                    SET source_branch = $1, updated_at = $2,
                        auto_merge_enabled = 0, auto_merge_style = '', auto_merge_by = NULL,
                        auto_merge_title = '', auto_merge_body = '', auto_merge_armed_at = NULL,
                        auto_merge_armed_head_sha = ''
                    WHERE id = $3 AND repo_id = $4 AND source_repo_id = $5 AND source_branch = $6 AND state = 'open'
                    RETURNING id")
                    .bind(snapshot.reference).bind(&at).bind(observed.id).bind(target.id)
                    .bind(source.id).bind(&observed.source_branch), fetch_optional)?;
                if updated.is_none() {
                    return Err(CrossForkError::Changed);
                }
                let pr = lock_pull_request(&mut tx, target.id, observed.number).await?;
                let detail = json!({"pr_number": pr.number, "head_sha": snapshot.head});
                (pr, "pr.fork_refreshed", detail)
            }
        };
        request_reviews(&mut tx, target, &request, snapshot.codeowners, &at).await?;
        let name = format!("{}/{}", target.namespace, target.name);
        storage_query!(&mut tx, sqlx::query("INSERT INTO audit_events
            (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
            VALUES ($1,$2,$3,$4,'repo',$5,$6,$7,$8,$9)")
            .bind(&at).bind(actor.actor.id).bind(&actor.actor.username).bind(action).bind(target.id)
            .bind(name).bind(actor.ip).bind(actor.user_agent).bind(details.to_string()), execute)?;
        Ok(CrossForkReservation { tx, request })
    }
}

fn same_lineage(rows: Vec<(i64, i64, i32)>, target: i64, source: i64) -> bool {
    let root = |id| {
        rows.iter()
            .filter(|(origin, _, _)| *origin == id)
            .max_by_key(|(_, _, depth)| *depth)
            .map(|(_, terminal, _)| *terminal)
    };
    target != source && root(target).is_some_and(|target_root| root(source) == Some(target_root))
}

#[derive(sqlx::FromRow)]
struct SourceScope {
    owner_id: i64,
    org_id: Option<i64>,
    namespace: String,
    name: String,
    private: bool,
    archived: bool,
}

async fn verify_source(
    tx: &mut UploadTransaction,
    target: &ReadableRepository,
    source: &ReadableRepository,
    actor_id: i64,
    target_writer: bool,
    refresh: bool,
) -> Result<(), CrossForkError> {
    let trailer = tx.locking_sql("", " FOR NO KEY UPDATE OF r");
    let sql = format!(
        "SELECT r.owner_id, r.org_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
        r.name, r.is_private <> 0 AS private, r.is_archived <> 0 AS archived FROM repos r
        JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
        WHERE r.id = $1 AND r.deleted_at = ''{trailer}"
    );
    let scope: SourceScope = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(source.id),
        fetch_optional
    )?
    .ok_or(CrossForkError::Changed)?;
    let target_private: bool = storage_query!(
        &mut *tx,
        sqlx::query_scalar("SELECT is_private <> 0 FROM repos WHERE id = $1").bind(target.id),
        fetch_one
    )?;
    if scope.namespace != source.namespace || scope.name != source.name {
        return Err(CrossForkError::Changed);
    }
    if scope.private && (!target_private || !target_writer) {
        return Err(CrossForkError::PrivateDestination);
    }
    if !scope.private && !refresh {
        return Ok(());
    }
    if scope.archived {
        return Err(CrossForkError::SourceForbidden);
    }
    let admin: bool = storage_query!(
        &mut *tx,
        sqlx::query_scalar("SELECT is_admin <> 0 FROM users WHERE id = $1").bind(actor_id),
        fetch_one
    )?;
    if admin || (scope.org_id.is_none() && scope.owner_id == actor_id) {
        return Ok(());
    }
    let trailer = tx.locking_sql("", " FOR SHARE");
    let sql = format!("SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2{trailer}");
    let member: Option<String> = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(scope.org_id)
            .bind(actor_id),
        fetch_optional
    )?;
    if matches!(member.as_deref(), Some("owner" | "admin" | "member")) {
        return Ok(());
    }
    let sql =
        format!("SELECT perm FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2{trailer}");
    let collaborator: Option<String> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(source.id)
            .bind(actor_id),
        fetch_optional
    )?;
    if matches!(collaborator.as_deref(), Some("admin" | "write")) {
        return Ok(());
    }
    Err(CrossForkError::SourceForbidden)
}

async fn verify_secret_mode(
    tx: &mut UploadTransaction,
    target: i64,
    expected: SecretProtectionMode,
) -> Result<(), CrossForkError> {
    let trailer = tx.locking_sql("", " FOR SHARE OF o");
    let sql = format!("WITH RECURSIVE parents(id) AS (
        SELECT org_id FROM repos WHERE id = $1 AND org_id IS NOT NULL
        UNION SELECT o.parent_id FROM orgs o JOIN parents p ON p.id = o.id WHERE o.parent_id IS NOT NULL
    ) SELECT o.id FROM orgs o JOIN parents p ON p.id = o.id ORDER BY o.id{trailer}");
    let _: Vec<i64> = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(target),
        fetch_all
    )?;
    let (local, ancestor): (String, String) = storage_query!(
        tx,
        sqlx::query_as(REPOSITORY_POLICY).bind(target),
        fetch_one
    )?;
    if SecretProtectionMode::parse(&local)?.max(SecretProtectionMode::parse(&ancestor)?) != expected
    {
        return Err(CrossForkError::Changed);
    }
    Ok(())
}
