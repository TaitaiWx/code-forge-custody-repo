use crate::{
    MergeStorageAdmission, Pool, SecretProtectionMode, Store,
    lfs_write::{UploadTransaction, storage_query},
    push_secrets::{REPOSITORY_POLICY, RepositoryPolicy},
    repository_tag_write::{TAG_ACCESS_RULES, effective_tag_access, tag_allows_writer},
};
use anyhow::{Context, Result, ensure};

#[derive(Debug, sqlx::FromRow)]
pub struct PushPolicyRepository {
    pub id: i64,
    pub namespace: String,
    pub name: String,
    pub username: Option<String>,
    pub can_write: bool,
    pub is_archived: bool,
    #[sqlx(flatten)]
    policy: RepositoryPolicy,
    pub default_branch: String,
    pub maintenance_message: Option<String>,
    pub git_storage_limited: bool,
    pub can_admin: bool,
}

impl PushPolicyRepository {
    pub fn approval_root(&self) -> Option<i64> {
        self.policy.approval_root
    }

    pub fn secret_mode(&self) -> Result<SecretProtectionMode> {
        self.policy.effective_mode()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushRefPolicy {
    Allow,
    RequireFastForward,
    Reject(String),
}

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct BranchProtection {
    pattern: String,
    pub(crate) require_pr: bool,
    pub(crate) block_force_push: bool,
    pub(crate) block_deletion: bool,
    require_codeowner_review: bool,
    pub(crate) requires_approvals: bool,
}

// UNION terminates cyclic organization hierarchies; lock acquisition rejects
// organization repositories without a root.
pub(crate) const APPROVAL_SCOPE: &str = "WITH RECURSIVE target AS (
    SELECT id, org_id, default_branch FROM repos WHERE id = $1 AND deleted_at = ''
), approval_groups(id, parent_id) AS (
    SELECT o.id, o.parent_id FROM orgs o JOIN target t ON t.org_id = o.id
    UNION
    SELECT o.id, o.parent_id FROM orgs o JOIN approval_groups g ON g.parent_id = o.id
)";

const BRANCH_PROTECTIONS: &str = "SELECT pattern, require_pr <> 0 AS require_pr,
    block_force_push <> 0 AS block_force_push, block_deletion <> 0 AS block_deletion,
    require_codeowner_review <> 0 AS require_codeowner_review,
    required_approvals > 0 AS requires_approvals
    FROM branch_protections WHERE repo_id = $1 ORDER BY pattern";

pub(crate) enum DirectBranchWrite {
    Allow,
    RequiresQueue,
    RequiresReview(&'static str),
}

fn branch_update_policy(requested: &str) -> String {
    format!(
        "{APPROVAL_SCOPE}
         SELECT refs.value, EXISTS (
            SELECT 1 FROM merge_queue_settings q WHERE q.repo_id = t.id
                AND q.branch = refs.value AND q.workflow <> ''
         ), EXISTS (
            SELECT 1 FROM approval_groups g JOIN group_merge_approvals p ON p.org_id = g.id
            WHERE p.required_approvals > 0 AND (
                (p.branch <> '' AND p.branch = refs.value)
                OR (p.branch = '' AND (t.default_branch = refs.value OR refs.value = $3))
            )
         ) FROM target t CROSS JOIN {requested} AS refs"
    )
}

pub(crate) async fn authorize_direct_branch_write(
    tx: &mut UploadTransaction,
    repo: i64,
    branch: &str,
    advertised_default: bool,
    approval_root: Option<i64>,
    creating_as_admin: bool,
) -> Result<Option<DirectBranchWrite>> {
    let roots = approval_root_sql();
    let (org, root): (Option<i64>, Option<i64>) = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(roots)).bind(repo),
        fetch_one
    )?;
    if root != approval_root || (org.is_some() && root.is_none()) {
        return Ok(None);
    }
    let sql = branch_update_policy("(SELECT CAST($2 AS TEXT) AS value)");
    let (_, queued, governed): (String, bool, bool) = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo)
            .bind(branch)
            .bind(advertised_default.then_some(branch)),
        fetch_one
    )?;
    if queued {
        return Ok(Some(DirectBranchWrite::RequiresQueue));
    }
    if governed && !creating_as_admin {
        return Ok(Some(DirectBranchWrite::RequiresReview(
            "branch requires a pull request under the organization approval policy",
        )));
    }
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!("{BRANCH_PROTECTIONS}{lock}");
    let protections: Vec<BranchProtection> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo),
        fetch_all
    )?;
    Ok(Some(match match_protection(&protections, branch) {
        Some(rule) if rule.require_pr || rule.require_codeowner_review => {
            DirectBranchWrite::RequiresReview("branch requires a pull request")
        }
        _ => DirectBranchWrite::Allow,
    }))
}

pub(crate) async fn lock_policy_groups(tx: &mut UploadTransaction, repo_id: i64) -> Result<()> {
    let UploadTransaction::Postgres(db) = tx else {
        return Ok(());
    };
    let sql = format!(
        "{APPROVAL_SCOPE} SELECT o.id FROM orgs o JOIN approval_groups g ON g.id = o.id ORDER BY o.id FOR SHARE OF o"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(repo_id)
        .execute(&mut **db)
        .await?;
    Ok(())
}

pub(crate) async fn quarantined_write_policy_matches(
    tx: &mut UploadTransaction,
    repo_id: i64,
    expected_secret_mode: SecretProtectionMode,
    storage: MergeStorageAdmission,
) -> Result<bool> {
    lock_policy_groups(tx, repo_id).await?;
    let quota = merge_storage_sql(tx.locking_sql("", " FOR SHARE"));
    let sql = format!(
        "WITH policy AS ({REPOSITORY_POLICY}),
            quota AS ({quota}) SELECT policy.*, quota.storage_limit, quota.size_bytes
            FROM policy CROSS JOIN quota"
    );
    #[derive(sqlx::FromRow)]
    struct Publication {
        #[sqlx(flatten)]
        policy: RepositoryPolicy,
        storage_limit: i64,
        size_bytes: i64,
    }
    let row: Publication = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo_id),
        fetch_one
    )?;
    Ok(row.policy.valid_root()
        && row.policy.effective_mode()? == expected_secret_mode
        && storage.matches(row.storage_limit, row.size_bytes))
}

macro_rules! policy_query {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(&pool.snapshot_pool()).await,
        }
    };
}

pub(crate) fn merge_storage_sql(lock: &str) -> String {
    format!(
        "SELECT CASE WHEN r.org_id IS NULL
            THEN (SELECT quota_bytes FROM users WHERE id = r.owner_id{lock})
            ELSE (SELECT storage_quota_bytes FROM orgs WHERE id = w.owner_id AND parent_id IS NULL{lock})
            END AS storage_limit, r.size_bytes
         FROM repos r JOIN repository_workspaces w ON w.repo_id = r.id
         WHERE r.id = $1 AND r.deleted_at = '' AND r.is_archived = 0"
    )
}

fn approval_root_sql() -> String {
    format!(
        "{APPROVAL_SCOPE}
             SELECT org_id, (SELECT id FROM approval_groups WHERE parent_id IS NULL)
             FROM target"
    )
}

impl Store {
    /// Resolves the root whose shared approval lock must be held until publication.
    pub async fn push_approval_root(&self, repo_id: i64) -> Result<Option<i64>> {
        let sql = approval_root_sql();
        let (org_id, root): (Option<i64>, Option<i64>) = policy_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo_id),
            fetch_one
        )
        .context("look up repository approval root")?;
        ensure!(
            org_id.is_none() || root.is_some_and(|id| id > 0),
            "repository organization has no approval root"
        );
        Ok(root)
    }

    /// Reloads the authenticated actor and repository from the writer after staging.
    pub async fn push_policy_repository(
        &self,
        repo_id: i64,
        actor_id: i64,
    ) -> Result<Option<PushPolicyRepository>> {
        self.require_write_access()?;
        let sql = format!("WITH policy AS ({REPOSITORY_POLICY}), candidate AS (
            SELECT r.id, r.name, r.default_branch,
                CAST(COALESCE(o.name, repo_owner.username) AS TEXT) AS namespace,
                CAST(actor.username AS TEXT) AS username,
                r.is_archived <> 0 AS is_archived,
                COALESCE(actor.is_admin <> 0, FALSE) AS is_site_admin,
                (r.org_id IS NULL AND COALESCE(r.owner_id = actor.id, FALSE)) AS personal_owner,
                COALESCE(m.role, '') AS org_role, COALESCE(c.perm, '') AS permission,
                CASE WHEN r.org_id IS NULL THEN repo_owner.quota_bytes
                     ELSE root.storage_quota_bytes END AS quota,
                ((r.org_id IS NULL AND w.kind = 'personal' AND w.owner_id = r.owner_id)
                    OR (r.org_id IS NOT NULL AND o.id IS NOT NULL AND root.id IS NOT NULL)) AS valid_workspace,
                CASE WHEN s.maintenance <> 0 THEN s.maintenance_msg END AS maintenance
            FROM repos r JOIN users repo_owner ON repo_owner.id = r.owner_id
            LEFT JOIN orgs o ON o.id = r.org_id
            LEFT JOIN repository_workspaces w ON w.repo_id = r.id
            LEFT JOIN orgs root ON w.kind = 'organization' AND root.id = w.owner_id
                AND root.parent_id IS NULL
            LEFT JOIN users actor ON actor.id = $2 AND actor.id > 0
                AND actor.deleted_at = '' AND actor.retired_at = ''
            LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = actor.id
            LEFT JOIN repo_collaborators c ON c.repo_id = r.id AND c.user_id = actor.id
            LEFT JOIN site_settings s ON s.id = 1
            WHERE r.id = $1 AND r.deleted_at = ''
        )
        SELECT id, namespace, name, username, is_archived, policy.*, default_branch,
            (is_site_admin OR personal_owner OR org_role IN ('owner', 'admin')) AS can_admin,
            (is_site_admin OR personal_owner OR org_role IN ('owner', 'admin', 'member')
                OR permission IN ('write', 'admin')) AS can_write,
            CASE WHEN NOT is_site_admin THEN maintenance END AS maintenance_message,
            (quota > 0) AS git_storage_limited, valid_workspace
        FROM candidate CROSS JOIN policy");

        #[derive(sqlx::FromRow)]
        struct RepositoryRow {
            #[sqlx(flatten)]
            repository: PushPolicyRepository,
            valid_workspace: Option<bool>,
        }

        let row: Option<RepositoryRow> = policy_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id),
            fetch_optional
        )
        .context("load repository push access")?;
        let Some(row) = row else {
            return Ok(None);
        };
        ensure!(
            row.valid_workspace == Some(true),
            "repository storage workspace could not be resolved"
        );
        ensure!(
            row.repository.policy.valid_root(),
            "repository organization has no approval root"
        );
        Ok(Some(row.repository))
    }

    pub async fn check_push_refs<'a>(
        &self,
        repo: &PushPolicyRepository,
        advertised_default: Option<&str>,
        updates: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> Result<Vec<PushRefPolicy>> {
        self.require_write_access()?;
        let updates: Vec<_> = updates.collect();
        let branches: Vec<_> = updates
            .iter()
            .filter_map(|(name, _, _)| name.strip_prefix("refs/heads/"))
            .collect();
        let mut rules = PushRules::default();
        if !branches.is_empty() {
            let (requested, input) = self.requested_values("$2", &branches)?;
            let sql = branch_update_policy(&requested);
            let rows: Vec<(String, bool, bool)> = policy_query!(
                self,
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo.id)
                    .bind(input)
                    .bind(advertised_default),
                fetch_all
            )
            .context("load branch merge queue and organization approval policy")?;
            rules.branches.extend(
                rows.into_iter()
                    .map(|(name, queued, governed)| (name, (queued, governed))),
            );
            rules.protections = self.branch_protections(repo.id).await?;
        }
        if updates
            .iter()
            .any(|(name, _, _)| name.starts_with("refs/tags/"))
        {
            rules.tags = policy_query!(
                self,
                sqlx::query_as(TAG_ACCESS_RULES).bind(repo.id),
                fetch_all
            )
            .context("load tag protections")?;
        }
        updates
            .into_iter()
            .map(|(name, before, after)| rules.check(repo, name, before, after))
            .collect()
    }

    async fn branch_protections(&self, repository_id: i64) -> Result<Vec<BranchProtection>> {
        policy_query!(
            self,
            sqlx::query_as(BRANCH_PROTECTIONS).bind(repository_id),
            fetch_all
        )
        .context("load branch protections")
    }

    pub(crate) async fn match_branch_protection(
        &self,
        repository_id: i64,
        branch: &str,
    ) -> Result<Option<BranchProtection>> {
        Ok(match_protection(
            &self.branch_protections(repository_id).await?,
            branch,
        ))
    }

    /// Records the measured repository size, including its quarantine. Quota
    /// accounting is serialized across concurrent uploads to the same owner.
    pub async fn admit_push_git_storage(&self, repo_id: i64, staged_size: i64) -> Result<bool> {
        ensure!(staged_size >= 0, "invalid staged repository size");
        let mut tx = self.begin_storage_transaction().await?;
        lock_storage_repository(&mut tx, repo_id).await?;
        if !admit_git_storage_in(&mut tx, repo_id, staged_size).await? {
            return Ok(false);
        }
        tx.commit().await.context("commit Git storage admission")?;
        Ok(true)
    }

    pub async fn merge_git_storage_limit(&self, repo_id: i64) -> Result<i64> {
        policy_query!(
            self,
            sqlx::query_scalar(sqlx::AssertSqlSafe(merge_storage_sql(""))).bind(repo_id),
            fetch_one
        )
        .context("read merge storage limit")
    }

    /// Charge the candidate in a fresh quota transaction. The final merge
    /// authorization separately locks and checks the same quota policy.
    pub async fn admit_merge_git_storage(
        &self,
        repo_id: i64,
        staged_size: i64,
        quota: i64,
    ) -> Result<Option<bool>> {
        let mut tx = self.begin_storage_transaction().await?;
        lock_storage_repository(&mut tx, repo_id).await?;
        let sql = merge_storage_sql(tx.locking_sql("", " FOR UPDATE"));
        let limit: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(repo_id),
            fetch_one
        )?;
        if limit != quota {
            return Ok(None);
        }
        if !admit_git_storage_in(&mut tx, repo_id, staged_size).await? {
            return Ok(Some(false));
        }
        tx.commit()
            .await
            .context("commit staged merge storage admission")?;
        Ok(Some(true))
    }
}

#[derive(Default)]
struct PushRules {
    branches: std::collections::HashMap<String, (bool, bool)>,
    protections: Vec<BranchProtection>,
    tags: Vec<(String, String)>,
}

impl PushRules {
    fn check(
        &self,
        repo: &PushPolicyRepository,
        reference: &str,
        old: &str,
        new: &str,
    ) -> Result<PushRefPolicy> {
        ensure!(
            old.len() == new.len()
                && matches!(old.len(), 40 | 64)
                && old
                    .bytes()
                    .chain(new.bytes())
                    .all(|b| b.is_ascii_hexdigit()),
            "invalid receive object IDs"
        );
        if repo.is_archived || !repo.can_write || repo.username.is_none() {
            return Ok(PushRefPolicy::Reject(
                "repository write access required".into(),
            ));
        }
        if let Some(message) = &repo.maintenance_message {
            return Ok(PushRefPolicy::Reject(message.clone()));
        }
        let creating = old.bytes().all(|byte| byte == b'0');
        let deleting = new.bytes().all(|byte| byte == b'0');
        if let Some(tag) = reference.strip_prefix("refs/tags/") {
            return self.check_tag(repo, tag, creating, deleting);
        }
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
            return Ok(PushRefPolicy::Allow);
        };

        let &(queued, governed) = self.branches.get(branch).context("missing branch policy")?;
        if queued {
            return Ok(PushRefPolicy::Reject(
                "target branch requires the merge queue".into(),
            ));
        }
        // Administrators may seed a new governed branch for future PRs.
        if governed && !(creating && !deleting && repo.can_admin) {
            return Ok(PushRefPolicy::Reject(
                "branch requires a pull request under the organization approval policy".into(),
            ));
        }

        let Some(effective) = match_protection(&self.protections, branch) else {
            return Ok(PushRefPolicy::Allow);
        };

        if deleting && !creating && (effective.block_deletion || effective.require_codeowner_review)
        {
            return Ok(PushRefPolicy::Reject(format!(
                "branch '{branch}' is protected: deletion not allowed"
            )));
        }
        if !deleting && (effective.require_pr || effective.require_codeowner_review) {
            return Ok(PushRefPolicy::Reject(format!(
                "branch '{branch}' is protected: open a pull request to merge changes"
            )));
        }
        if !creating && !deleting && effective.block_force_push {
            return Ok(PushRefPolicy::RequireFastForward);
        }
        Ok(PushRefPolicy::Allow)
    }

    fn check_tag(
        &self,
        repo: &PushPolicyRepository,
        tag: &str,
        creating: bool,
        deleting: bool,
    ) -> Result<PushRefPolicy> {
        let pairs = self
            .tags
            .iter()
            .map(|(pattern, access)| (pattern.as_str(), access.as_str()));
        let access = effective_tag_access(pairs, tag);
        if access.is_some() {
            let reason = if deleting {
                Some(format!("protected tag {tag} must be deleted from Forge"))
            } else if !creating {
                Some(format!("protected tag {tag} cannot be moved"))
            } else if !tag_allows_writer(access, repo.can_admin) {
                Some(format!("creation of protected tag {tag} is restricted"))
            } else {
                None
            };
            if let Some(reason) = reason {
                return Ok(PushRefPolicy::Reject(reason));
            }
        }
        Ok(PushRefPolicy::Allow)
    }
}

fn match_protection(protections: &[BranchProtection], branch: &str) -> Option<BranchProtection> {
    let mut matches = protections
        .iter()
        .filter(|protection| branch_pattern_matches(&protection.pattern, branch));
    let mut effective = matches.next()?.clone();
    // The first matching rule supplies base protection flags; all matching
    // codeowner and explicit approval rules are combined.
    effective.require_pr |= effective.requires_approvals;
    for protection in matches {
        effective.require_codeowner_review |= protection.require_codeowner_review;
        if protection.requires_approvals {
            effective.requires_approvals = true;
            effective.require_pr = true;
            effective.block_force_push |= protection.block_force_push;
            effective.block_deletion |= protection.block_deletion;
        }
    }
    Some(effective)
}

async fn lock_storage_repository(tx: &mut UploadTransaction, repo_id: i64) -> Result<()> {
    if let UploadTransaction::Postgres(connection) = tx {
        sqlx::query_scalar::<_, i64>("SELECT id FROM repos WHERE id = $1 FOR UPDATE")
            .bind(repo_id)
            .fetch_one(&mut **connection)
            .await
            .context("lock repository storage")?;
    }
    Ok(())
}

/// Account Git bytes within a caller's transaction after locking its repo
/// row, serializing with personal and organization quota writes.
pub(crate) async fn admit_git_storage_in(
    tx: &mut UploadTransaction,
    repo_id: i64,
    staged_size: i64,
) -> Result<bool> {
    ensure!(staged_size >= 0, "invalid staged repository size");
    let (owner_id, workspace, root_org, old_size): (i64, String, Option<i64>, i64) =
        storage_query!(
            &mut *tx,
            sqlx::query_as(
                "SELECT r.owner_id, w.workspace_id,
                        CASE WHEN w.kind = 'organization' THEN w.owner_id END, r.size_bytes
                     FROM repos r JOIN repository_workspaces w ON w.repo_id = r.id
                     WHERE r.id = $1 AND r.deleted_at = '' AND r.is_archived = 0"
            )
            .bind(repo_id),
            fetch_one
        )
        .context("load locked repository storage")?;

    if let Some(org_id) = root_org {
        let sql = tx.locking_sql(
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR UPDATE",
        );
        let quota: i64 = storage_query!(&mut *tx, sqlx::query_scalar(sql).bind(org_id), fetch_one)
            .context("lock organization storage quota")?;
        if quota > 0
            && staged_size > 0
            && !tx
                .organization_storage_fits(
                    &workspace,
                    org_id,
                    quota,
                    i128::from(staged_size) - i128::from(old_size),
                )
                .await
                .context("check organization storage usage")?
        {
            return Ok(false);
        }
    } else if staged_size > 0
        && !personal_git_storage_fits(
            &mut *tx,
            owner_id,
            i128::from(staged_size) - i128::from(old_size),
        )
        .await?
    {
        return Ok(false);
    }
    storage_query!(
        tx,
        sqlx::query("UPDATE repos SET size_bytes = $1 WHERE id = $2")
            .bind(staged_size)
            .bind(repo_id),
        execute
    )
    .context("reserve staged Git storage")?;
    Ok(true)
}

pub(crate) async fn personal_git_storage_fits(
    tx: &mut UploadTransaction,
    owner_id: i64,
    bytes_delta: i128,
) -> Result<bool> {
    let sql = tx.locking_sql(
        "SELECT quota_bytes FROM users WHERE id = $1",
        "SELECT quota_bytes FROM users WHERE id = $1 FOR UPDATE",
    );
    let quota: i64 = storage_query!(&mut *tx, sqlx::query_scalar(sql).bind(owner_id), fetch_one)
        .context("lock personal storage quota")?;
    if quota <= 0 {
        return Ok(true);
    }
    let used: i64 = storage_query!(
        tx,
        sqlx::query_scalar(
            "SELECT CAST(COALESCE(SUM(size_bytes), 0) AS BIGINT) FROM repos
             WHERE owner_id = $1 AND org_id IS NULL AND deleted_at = ''"
        )
        .bind(owner_id),
        fetch_one
    )
    .context("check personal storage usage")?;
    Ok(i128::from(used) + bytes_delta <= i128::from(quota))
}

// Match branch protection glob patterns by searching for the first matching
// chunk after `*` without crossing `/`.
pub fn branch_pattern_matches(pattern: &str, branch: &str) -> bool {
    let mut pattern = pattern.as_bytes();
    let mut branch = branch.as_bytes();
    while let Some(first) = pattern.first() {
        let search = *first == b'*';
        while pattern.starts_with(b"*") {
            pattern = &pattern[1..];
        }
        let Some(chunk) = parse_glob_chunk(&mut pattern) else {
            return false;
        };
        if search && chunk.is_empty() {
            return !branch.contains(&b'/');
        }
        loop {
            if let Some(rest) = match_glob_chunk(&chunk, branch)
                && (rest.is_empty() || !pattern.is_empty())
            {
                branch = rest;
                break;
            }
            if !search || branch.first().is_none_or(|byte| *byte == b'/') {
                return false;
            }
            branch = &branch[1..];
        }
    }
    branch.is_empty()
}

pub fn valid_branch_pattern(pattern: &str) -> bool {
    let mut pattern = pattern.as_bytes();
    while !pattern.is_empty() {
        while pattern.starts_with(b"*") {
            pattern = &pattern[1..];
        }
        if parse_glob_chunk(&mut pattern).is_none() {
            return false;
        }
    }
    true
}

enum GlobTerm {
    Literal(u8),
    Character,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

fn parse_glob_chunk(pattern: &mut &[u8]) -> Option<Vec<GlobTerm>> {
    let mut terms = Vec::new();
    while let Some((&byte, rest)) = pattern.split_first() {
        if byte == b'*' {
            break;
        }
        *pattern = rest;
        terms.push(match byte {
            b'?' => GlobTerm::Character,
            b'[' => parse_glob_class(pattern)?,
            b'\\' => {
                let (&literal, rest) = pattern.split_first()?;
                *pattern = rest;
                GlobTerm::Literal(literal)
            }
            literal => GlobTerm::Literal(literal),
        });
    }
    Some(terms)
}

fn parse_glob_class(pattern: &mut &[u8]) -> Option<GlobTerm> {
    let negated = pattern.starts_with(b"^");
    if negated {
        *pattern = &pattern[1..];
    }
    let mut ranges = Vec::new();
    while !pattern.starts_with(b"]") || ranges.is_empty() {
        let start = glob_class_character(pattern)?;
        let end = if pattern.starts_with(b"-") {
            *pattern = &pattern[1..];
            glob_class_character(pattern)?
        } else {
            start
        };
        ranges.push((start, end));
    }
    *pattern = &pattern[1..];
    Some(GlobTerm::Class { negated, ranges })
}

fn glob_class_character(pattern: &mut &[u8]) -> Option<char> {
    match pattern.first()? {
        b'-' | b']' => return None,
        b'\\' => *pattern = &pattern[1..],
        _ => {}
    }
    take_character(pattern)
}

fn match_glob_chunk<'a>(terms: &[GlobTerm], mut branch: &'a [u8]) -> Option<&'a [u8]> {
    for term in terms {
        match term {
            GlobTerm::Literal(literal) => {
                let (first, rest) = branch.split_first()?;
                if first != literal {
                    return None;
                }
                branch = rest;
            }
            GlobTerm::Character => {
                if take_character(&mut branch)? == '/' {
                    return None;
                }
            }
            GlobTerm::Class { negated, ranges } => {
                let character = take_character(&mut branch)?;
                if ranges
                    .iter()
                    .any(|range| (range.0..=range.1).contains(&character))
                    == *negated
                {
                    return None;
                }
            }
        }
    }
    Some(branch)
}

fn take_character(input: &mut &[u8]) -> Option<char> {
    // A `*` may have skipped part of a UTF-8 character; consume one invalid
    // byte as U+FFFD when matching `?` or a character class.
    let prefix = &input[..input.len().min(4)];
    let character = prefix.utf8_chunks().next()?.valid().chars().next();
    *input = &input[character.map_or(1, char::len_utf8)..];
    Some(character.unwrap_or(char::REPLACEMENT_CHARACTER))
}
