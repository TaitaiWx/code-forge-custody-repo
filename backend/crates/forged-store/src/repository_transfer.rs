use anyhow::{Context, Result};

use crate::{
    AccountCredential, CiRequestContext, PipelineControlError, Pool, ReadableRepository,
    Repository, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_ci::ensure_dispatch_workspace,
    push_policy::{APPROVAL_SCOPE, personal_git_storage_fits},
};

#[derive(Debug)]
pub enum RepositoryTransferError {
    Repository(PipelineControlError),
    UnknownNamespace,
    Unauthorized,
    DestinationForbidden,
    DestinationPrivateOnly,
    NameTaken,
    WikiCollision,
    ApprovalPolicy,
    ActivePipelines,
    ActiveUploads,
    Quota,
    Unavailable(anyhow::Error),
}

impl From<PipelineControlError> for RepositoryTransferError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for RepositoryTransferError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for RepositoryTransferError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

pub struct PendingRepositoryTransfer {
    tx: UploadTransaction,
    repository: ReadableRepository,
    move_wiki: bool,
}

impl PendingRepositoryTransfer {
    pub fn repository(&self) -> &ReadableRepository {
        &self.repository
    }

    pub fn move_wiki(&self) -> bool {
        self.move_wiki
    }

    pub async fn commit(self) -> Result<ReadableRepository> {
        self.tx
            .commit()
            .await
            .context("commit repository transfer")?;
        Ok(self.repository)
    }
}

#[derive(sqlx::FromRow)]
struct Destination {
    namespace: String,
    owner_id: i64,
    org_id: Option<i64>,
    workspace: String,
    workspace_owner: i64,
    permits_public: bool,
    permits_creation: bool,
}

impl Store {
    /// An account deactivation can send the row to trash while recovery waits.
    pub async fn repository_transfer_location(&self, id: i64) -> Result<(String, String)> {
        const SQL: &str = "SELECT CAST(COALESCE(o.name, u.username) AS TEXT), r.name FROM repos r
            JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id WHERE r.id = $1";
        let location = match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(SQL).bind(id).fetch_one(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(SQL).bind(id).fetch_one(pool).await,
        }?;
        Ok(location)
    }

    /// Keep both namespace slots reserved until Git and Wiki directories move.
    /// The caller holds the repository location, queue and source approval locks.
    pub async fn prepare_repository_transfer(
        &self,
        source: &ReadableRepository,
        destination: &str,
        approval_root: Option<i64>,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
    ) -> Result<PendingRepositoryTransfer, RepositoryTransferError> {
        use RepositoryTransferError::*;
        let actor = request.actor.id;
        let mut tx = self
            .begin_repository_admin_change(source, request.actor)
            .await?;
        if !lock_account_credential(&mut tx, actor, credential).await? {
            return Err(Unauthorized);
        }
        let site_admin: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT is_admin <> 0 FROM users WHERE id = $1").bind(actor),
            fetch_one
        )?;
        prepare_transfer(
            tx,
            source,
            destination,
            approval_root,
            Some((request, site_admin)),
        )
        .await
    }

    /// Prepare a local CLI repository transfer targeting a personal account.
    pub async fn prepare_cli_repository_transfer(
        &self,
        repository: &Repository,
        destination: &str,
        approval_root: Option<i64>,
    ) -> Result<PendingRepositoryTransfer, RepositoryTransferError> {
        let (tx, source) = self.begin_cli_repository_change(repository).await?;
        prepare_transfer(tx, &source, destination, approval_root, None).await
    }
}

async fn prepare_transfer(
    mut tx: UploadTransaction,
    source: &ReadableRepository,
    destination: &str,
    approval_root: Option<i64>,
    request: Option<(&CiRequestContext<'_>, bool)>,
) -> Result<PendingRepositoryTransfer, RepositoryTransferError> {
    use RepositoryTransferError::*;
    let id = source.id;
    let actor = request.map(|(context, site_admin)| (context.actor.id, site_admin));
    let destination = resolve_destination(&mut tx, destination, actor).await?;
    if destination
        .namespace
        .eq_ignore_ascii_case(&source.namespace)
    {
        return Err(NameTaken);
    }
    let (workspace, private): (String, bool) = storage_query!(
        &mut tx,
        sqlx::query_as(
            "SELECT w.workspace_id, r.is_private <> 0 FROM repos r
                JOIN repository_workspaces w ON w.repo_id = r.id WHERE r.id = $1"
        )
        .bind(id),
        fetch_one
    )?;
    if !destination.permits_public && !private {
        return Err(DestinationPrivateOnly);
    }
    check_approval_rules(&mut tx, source, destination.org_id, approval_root, actor).await?;
    if workspace != destination.workspace {
        check_workspace_transfer(&mut tx, id, &destination).await?;
    }
    let move_wiki =
        !crate::repository_wiki::wiki_path_claimed_in(&mut tx, &source.namespace, &source.name)
            .await?;
    if crate::repository_wiki::wiki_path_claimed_in(&mut tx, &destination.namespace, &source.name)
        .await?
    {
        return Err(WikiCollision);
    }
    // Reject transfers when a `.wiki`-suffixed repository collides with a
    // repository name reserved for Wiki at either the source or destination.
    if source.name.to_ascii_lowercase().ends_with(".wiki") {
        let base = &source.name[..source.name.len() - ".wiki".len()];
        let exists: bool = storage_query!(
                &mut tx,
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM repos r JOIN users u ON u.id = r.owner_id
                    LEFT JOIN orgs o ON o.id = r.org_id WHERE LOWER(CAST(COALESCE(o.name, u.username) AS TEXT)) IN (LOWER($1), LOWER($2))
                    AND LOWER(r.name) = LOWER($3))").bind(&source.namespace).bind(&destination.namespace).bind(base),
                fetch_one
            )?;
        if exists {
            return Err(WikiCollision);
        }
    }
    let timestamp = now();
    storage_query!(
        &mut tx,
        sqlx::query("UPDATE repos SET owner_id = $2, org_id = $3, updated_at = $4 WHERE id = $1")
            .bind(id)
            .bind(destination.owner_id)
            .bind(destination.org_id)
            .bind(&timestamp),
        execute
    )
    .map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|error| error.is_unique_violation())
        {
            NameTaken
        } else {
            error.into()
        }
    })?;
    ensure_dispatch_workspace(&mut tx, id).await?;
    storage_query!(
            &mut tx,
            sqlx::query("UPDATE runners SET disabled_reason = 'repository transferred; register this runner again'
                WHERE repo_id = $1 AND COALESCE(disabled_reason, '') = ''").bind(id),
            execute
        )?;
    storage_query!(
            &mut tx,
            sqlx::query("UPDATE repo_push_mirrors SET enabled = 0, credential = '', username = '',
                synced_refs = '{}', prune_deleted = 0, overwrite_diverged = 0, status = 'paused', last_error = '',
                last_success_at = '', last_started_at = '', failures = 0, due_at_ms = 0 WHERE repo_id = $1").bind(id),
            execute
        )?;
    // The receiving namespace must authorize its own destinations. A
    // former webhook URL or transport error may contain its owner's token.
    storage_query!(
        &mut tx,
        sqlx::query("UPDATE webhooks SET active = 0, url = '', secret = '' WHERE repo_id = $1")
            .bind(id),
        execute
    )?;
    storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE webhook_deliveries
                 SET last_error = CASE WHEN status = 'pending' THEN 'repository transferred' ELSE '' END,
                     finished_at = CASE WHEN status = 'pending' THEN $2 ELSE finished_at END,
                     status = CASE WHEN status = 'pending' THEN 'failed' ELSE status END,
                     lease_token = '', lease_until_ms = 0
                 WHERE webhook_id IN (SELECT id FROM webhooks WHERE repo_id = $1)
                     AND (status = 'pending' OR last_error <> '')"
            )
            .bind(id)
            .bind(&timestamp),
            execute
        )?;
    let repository: ReadableRepository = storage_query!(
        &mut tx,
        sqlx::query_as(
            "SELECT id, org_id, $2 AS namespace, name, description, is_private <> 0 AS is_private,
                    is_archived <> 0 AS is_archived, wiki_enabled <> 0 AS wiki_enabled, parent_id,
                    default_branch, updated_at, FALSE AS can_write FROM repos WHERE id = $1"
        )
        .bind(id)
        .bind(&destination.namespace),
        fetch_one
    )?;
    record_transfer(
        &mut tx,
        source,
        &repository,
        destination.org_id.is_some(),
        &timestamp,
        request.map(|(context, _)| context),
    )
    .await?;
    Ok(PendingRepositoryTransfer {
        tx,
        repository,
        move_wiki,
    })
}

async fn resolve_destination(
    tx: &mut UploadTransaction,
    namespace: &str,
    actor: Option<(i64, bool)>,
) -> Result<Destination, RepositoryTransferError> {
    use RepositoryTransferError::*;
    let user_sql = tx.locking_sql(
        "SELECT CAST(u.username AS TEXT) AS namespace, u.id AS owner_id, NULL AS org_id,
            w.workspace_id AS workspace, w.owner_id AS workspace_owner, TRUE AS permits_public, TRUE AS permits_creation
         FROM users u JOIN namespace_workspaces w ON w.namespace_id = u.id AND w.kind = 'personal'
         WHERE u.username = $1 AND u.id > 0 AND u.deleted_at = '' AND u.retired_at = ''",
        "SELECT CAST(u.username AS TEXT) AS namespace, u.id AS owner_id, CAST(NULL AS BIGINT) AS org_id,
            w.workspace_id AS workspace, w.owner_id AS workspace_owner, TRUE AS permits_public, TRUE AS permits_creation
         FROM users u JOIN namespace_workspaces w ON w.namespace_id = u.id AND w.kind = 'personal'
         WHERE u.username = CAST($1 AS citext) AND u.id > 0 AND u.deleted_at = '' AND u.retired_at = '' FOR SHARE OF u",
    );
    if let Some(user) = storage_query!(
        &mut *tx,
        sqlx::query_as(user_sql).bind(namespace),
        fetch_optional
    )? {
        return Ok(user);
    }
    let (actor, site_admin) = actor.ok_or(UnknownNamespace)?;
    let org_sql = tx.locking_sql(
        "SELECT CAST(o.name AS TEXT) AS namespace, CAST($2 AS BIGINT) AS owner_id, o.id AS org_id,
            w.workspace_id AS workspace, w.owner_id AS workspace_owner, o.allow_public_repos <> 0 AS permits_public,
            o.allow_repo_creation <> 0 AS permits_creation
         FROM orgs o JOIN namespace_workspaces w ON w.namespace_id = o.id AND w.kind = 'organization'
         WHERE o.name = $1",
        "SELECT CAST(o.name AS TEXT) AS namespace, CAST($2 AS BIGINT) AS owner_id, o.id AS org_id,
            w.workspace_id AS workspace, w.owner_id AS workspace_owner, o.allow_public_repos <> 0 AS permits_public,
            o.allow_repo_creation <> 0 AS permits_creation
         FROM orgs o JOIN namespace_workspaces w ON w.namespace_id = o.id AND w.kind = 'organization'
         WHERE o.name = CAST($1 AS citext) FOR NO KEY UPDATE OF o",
    );
    let destination: Destination = storage_query!(
        &mut *tx,
        sqlx::query_as(org_sql).bind(namespace).bind(actor),
        fetch_optional
    )?
    .ok_or(UnknownNamespace)?;
    if !site_admin {
        let member_sql = tx.locking_sql(
            "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2",
            "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2 FOR SHARE",
        );
        let role: Option<String> = storage_query!(
            &mut *tx,
            sqlx::query_scalar(member_sql)
                .bind(destination.org_id)
                .bind(actor),
            fetch_optional
        )?;
        match role.as_deref() {
            Some("owner" | "admin") => {}
            Some("member") if destination.permits_creation => {}
            _ => return Err(DestinationForbidden),
        }
    }
    Ok(destination)
}

async fn check_approval_rules(
    tx: &mut UploadTransaction,
    source: &ReadableRepository,
    destination: Option<i64>,
    expected_root: Option<i64>,
    actor: Option<(i64, bool)>,
) -> Result<(), RepositoryTransferError> {
    use RepositoryTransferError::*;
    let sql = format!(
        "{APPROVAL_SCOPE} SELECT NULLIF((SELECT id FROM approval_groups WHERE parent_id IS NULL), 0) FROM target"
    );
    let root: Option<i64> = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(source.id),
        fetch_one
    )?;
    if root != expected_root {
        return Err(Repository(PipelineControlError::RepositoryChanged));
    }
    let Some((actor, false)) = actor else {
        return Ok(());
    };
    if root.is_none() {
        return Ok(());
    }
    let lock = tx.locking_sql("", " FOR SHARE OF m");
    let sql = format!(
        "{APPROVAL_SCOPE} SELECT m.org_id FROM org_members m
        JOIN approval_groups g ON g.id = m.org_id WHERE m.user_id = $2 ORDER BY m.org_id{lock}"
    );
    let _: Vec<i64> = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(source.id)
            .bind(actor),
        fetch_all
    )?;
    let sql = format!("{APPROVAL_SCOPE}, destination_groups(id, parent_id) AS (
        SELECT id, parent_id FROM orgs WHERE id = $2
        UNION
        SELECT o.id, o.parent_id FROM orgs o JOIN destination_groups g ON o.id = g.parent_id
     ), lost_rules AS (
        SELECT DISTINCT g.id FROM approval_groups g JOIN group_merge_approvals a ON a.org_id = g.id
        WHERE a.required_approvals > 0 AND NOT EXISTS (SELECT 1 FROM destination_groups d WHERE d.id = g.id)
     ), role_scope(rule_id, group_id, parent_id, depth) AS (
        SELECT r.id, o.id, o.parent_id, 0 FROM lost_rules r JOIN orgs o ON o.id = r.id
        UNION ALL
        SELECT a.rule_id, o.id, o.parent_id, a.depth + 1 FROM role_scope a JOIN orgs o ON o.id = a.parent_id
        WHERE a.depth < 19
     ) SELECT EXISTS (SELECT 1 FROM lost_rules r WHERE COALESCE((
        SELECT m.role FROM role_scope a JOIN org_members m ON m.org_id = a.group_id AND m.user_id = $3
        WHERE a.rule_id = r.id ORDER BY a.depth LIMIT 1
     ), '') NOT IN ('owner', 'admin'))");
    let restricted: bool = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(source.id)
            .bind(destination)
            .bind(actor),
        fetch_one
    )?;
    if restricted {
        return Err(ApprovalPolicy);
    }
    Ok(())
}

async fn check_workspace_transfer(
    tx: &mut UploadTransaction,
    id: i64,
    destination: &Destination,
) -> Result<(), RepositoryTransferError> {
    use RepositoryTransferError::*;
    let (active, uploads): (bool, bool) = storage_query!(
        &mut *tx,
        sqlx::query_as("SELECT EXISTS (SELECT 1 FROM pipelines
            WHERE repo_id = $1 AND status IN ('pending', 'running', 'awaiting_approval')),
            (EXISTS (SELECT 1 FROM storage_upload_reservations WHERE repo_id = $1 AND expires_at > $2)
             OR EXISTS (SELECT 1 FROM ci_artifact_pending_objects u JOIN pipelines p ON p.id = u.pipeline_id
                 WHERE p.repo_id = $1 AND u.expires_at > $2))")
            .bind(id).bind(jiff::Timestamp::now().as_millisecond()),
        fetch_one
    )?;
    if active {
        return Err(ActivePipelines);
    }
    if uploads {
        return Err(ActiveUploads);
    }
    if destination.org_id.is_none() {
        let git_bytes: i64 = storage_query!(
            &mut *tx,
            sqlx::query_scalar("SELECT size_bytes FROM repos WHERE id = $1").bind(id),
            fetch_one
        )?;
        if git_bytes > 0
            && !personal_git_storage_fits(tx, destination.owner_id, i128::from(git_bytes)).await?
        {
            return Err(Quota);
        }
        return Ok(());
    }
    let root = destination.workspace_owner;
    let sql = tx.locking_sql(
        "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
        "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR NO KEY UPDATE",
    );
    let limit: i64 = storage_query!(&mut *tx, sqlx::query_scalar(sql).bind(root), fetch_one)?;
    if limit == 0 {
        return Ok(());
    }
    let (git, lfs, releases, artifacts, cache): (i64, i64, i64, i64, i64) = storage_query!(
        &mut *tx,
        sqlx::query_as("SELECT size_bytes,
            CAST(COALESCE((SELECT SUM(size) FROM lfs_objects WHERE repo_id = $1), 0) AS BIGINT),
            CAST(COALESCE((SELECT SUM(a.size_bytes) FROM release_assets a JOIN releases v ON v.id = a.release_id WHERE v.repo_id = $1), 0) AS BIGINT),
            CAST(COALESCE((SELECT SUM(a.size_bytes) FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id WHERE p.repo_id = $1), 0) AS BIGINT),
            CAST(COALESCE((SELECT SUM(blob_size) FROM ci_cache WHERE repo_id = $1), 0) AS BIGINT)
            FROM repos WHERE id = $1").bind(id),
        fetch_one
    )?;
    let needed = [git, lfs, releases, artifacts, cache]
        .into_iter()
        .map(i128::from)
        .sum::<i128>();
    if needed > 0
        && !tx
            .organization_storage_fits(&destination.workspace, root, limit, needed)
            .await?
    {
        return Err(Quota);
    }
    Ok(())
}

async fn record_transfer(
    tx: &mut UploadTransaction,
    source: &ReadableRepository,
    destination: &ReadableRepository,
    organization: bool,
    timestamp: &str,
    request: Option<&CiRequestContext<'_>>,
) -> Result<()> {
    let old = format!("{}/{}", source.namespace, source.name);
    let kind = if organization { "org" } else { "user" };
    let mut detail = serde_json::json!({ "to": destination.namespace, "kind": kind });
    let (actor_id, actor_name, ip, user_agent) = if let Some(request) = request {
        (
            Some(request.actor.id),
            request.actor.username.as_str(),
            request.ip,
            request.user_agent,
        )
    } else {
        detail["source"] = "cli".into();
        (None, "", "", "")
    };
    storage_query!(
        tx,
        sqlx::query("INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
             VALUES ($1, $2, $3, 'repo.transfer', 'repo', $4, $5, $6, $7, $8)")
            .bind(timestamp).bind(actor_id).bind(actor_name).bind(source.id).bind(old)
            .bind(ip).bind(user_agent).bind(detail.to_string()),
        execute
    )?;
    Ok(())
}
