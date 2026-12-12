use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryLabel {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub description: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryMilestone {
    pub id: i64,
    pub title: String,
    pub description: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_at: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug)]
pub enum LabelTarget {
    Issue(i64),
    PullRequest(i64),
}

#[derive(Debug)]
pub enum IssueMetadataError {
    Repository(PipelineControlError),
    CredentialChanged,
    NameRequired,
    LabelExists,
    LabelNotFound,
    LabelOutsideRepository,
    TargetNotFound(LabelTarget),
    TitleRequired,
    MilestoneExists,
}

impl From<PipelineControlError> for IssueMetadataError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for IssueMetadataError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}

macro_rules! fetch_all {
    ($store:expr, $query:expr) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).fetch_all(pool).await,
            Pool::Postgres(pool) => ($query).fetch_all(pool).await,
        }
    };
}

impl Store {
    pub async fn repository_labels(
        &self,
        repo_id: i64,
        actor_id: Option<i64>,
    ) -> Result<Vec<RepositoryLabel>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT l.id, l.name, l.color, l.description FROM labels l
             JOIN visible_repo r ON r.id = l.repo_id ORDER BY l.name"
        );
        fetch_all!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id.unwrap_or(0))
        )
        .context("list repository labels")
    }

    pub async fn pull_request_labels(
        &self,
        repo_id: i64,
        actor_id: Option<i64>,
        request_id: i64,
    ) -> Result<Vec<RepositoryLabel>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT l.id, l.name, l.color, l.description FROM visible_repo r
             JOIN pull_requests p ON p.repo_id = r.id AND p.id = $3
             JOIN pr_labels a ON a.pr_id = p.id
             JOIN labels l ON l.id = a.label_id AND l.repo_id = r.id
             ORDER BY l.name"
        );
        fetch_all!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id.unwrap_or(0))
                .bind(request_id)
        )
        .context("list pull request labels")
    }

    pub async fn create_repository_label(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        name: &str,
        color: &str,
        description: &str,
    ) -> Result<i64, IssueMetadataError> {
        let mut tx = self
            .begin_issue_metadata_change(repo, actor, credential)
            .await?;
        if name.is_empty() {
            return Err(IssueMetadataError::NameRequired);
        }
        let color = if color.is_empty() { "#7aa2ff" } else { color };
        let created: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO labels (repo_id, name, color, description, created_at)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (repo_id, name) DO NOTHING RETURNING id"
            )
            .bind(repo.id)
            .bind(name)
            .bind(color)
            .bind(description)
            .bind(now()),
            fetch_optional
        )
        .context("create repository label")?;
        let id = created.ok_or(IssueMetadataError::LabelExists)?;
        tx.commit().await.context("commit repository label")?;
        Ok(id)
    }

    pub async fn delete_repository_label(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<(), IssueMetadataError> {
        let mut tx = self
            .begin_issue_metadata_change(repo, actor, credential)
            .await?;
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar("DELETE FROM labels WHERE repo_id = $1 AND id = $2 RETURNING id")
                .bind(repo.id)
                .bind(id),
            fetch_optional
        )
        .context("delete repository label")?;
        deleted.ok_or(IssueMetadataError::LabelNotFound)?;
        tx.commit().await.context("commit label deletion")?;
        Ok(())
    }

    pub async fn replace_repository_labels(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        target: LabelTarget,
        label_ids: &[i64],
    ) -> Result<(), IssueMetadataError> {
        let mut tx = self
            .begin_issue_metadata_change(repo, actor, credential)
            .await?;
        let (items, assignments, item_key, number) = match target {
            LabelTarget::Issue(number) => ("issues", "issue_labels", "issue_id", number),
            LabelTarget::PullRequest(number) => ("pull_requests", "pr_labels", "pr_id", number),
        };
        let item_lock = tx.locking_sql("", " FOR NO KEY UPDATE");
        let item_sql =
            format!("SELECT id FROM {items} WHERE repo_id = $1 AND number = $2{item_lock}");
        let item_id: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(item_sql))
                .bind(repo.id)
                .bind(number),
            fetch_optional
        )
        .context("find label assignment target")?;
        let item_id = item_id.ok_or(IssueMetadataError::TargetNotFound(target))?;

        // Keep the target and its labels in the same repository until commit.
        let label_sql = tx.locking_sql(
            "SELECT id FROM labels WHERE repo_id = $1 AND id = $2",
            "SELECT id FROM labels WHERE repo_id = $1 AND id = $2 FOR SHARE",
        );
        let mut selected = HashSet::new();
        for &label_id in label_ids {
            if !selected.insert(label_id) {
                continue;
            }
            let owned: Option<i64> = storage_query!(
                &mut tx,
                sqlx::query_scalar(label_sql).bind(repo.id).bind(label_id),
                fetch_optional
            )
            .context("validate repository label assignment")?;
            owned.ok_or(IssueMetadataError::LabelOutsideRepository)?;
        }

        let clear = format!("DELETE FROM {assignments} WHERE {item_key} = $1");
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(clear)).bind(item_id),
            execute
        )
        .context("clear previous label assignments")?;
        let assign = Arc::new(format!(
            "INSERT INTO {assignments} ({item_key}, label_id) VALUES ($1, $2)"
        ));
        for label_id in selected {
            storage_query!(
                &mut tx,
                sqlx::query(sqlx::AssertSqlSafe(Arc::clone(&assign)))
                    .bind(item_id)
                    .bind(label_id),
                execute
            )
            .context("assign repository label")?;
        }
        tx.commit().await.context("commit label replacement")?;
        Ok(())
    }

    pub async fn repository_milestones(
        &self,
        repo_id: i64,
        actor_id: Option<i64>,
        state: &str,
    ) -> Result<Vec<RepositoryMilestone>> {
        let state = match state {
            "open" | "closed" => Some(state),
            _ => None,
        };
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT m.id, m.title, m.description, m.state, m.due_at, m.created_at
             FROM milestones m JOIN visible_repo r ON r.id = m.repo_id
             WHERE m.state = COALESCE($3, m.state) ORDER BY m.created_at DESC"
        );
        let mut milestones: Vec<RepositoryMilestone> = fetch_all!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id.unwrap_or(0))
                .bind(state)
        )
        .context("list repository milestones")?;
        for milestone in &mut milestones {
            milestone.created_at = display_timestamp(&milestone.created_at);
            milestone.due_at = milestone.due_at.as_deref().map(display_timestamp);
        }
        Ok(milestones)
    }

    pub async fn create_repository_milestone(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        title: &str,
        description: &str,
        due_at: Option<DateTime<Utc>>,
    ) -> Result<i64, IssueMetadataError> {
        let mut tx = self
            .begin_issue_metadata_change(repo, actor, credential)
            .await?;
        if title.is_empty() {
            return Err(IssueMetadataError::TitleRequired);
        }
        let due_at = due_at.map(|time| time.to_rfc3339_opts(SecondsFormat::AutoSi, true));
        let created: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO milestones (repo_id, title, description, state, due_at, created_at)
                 VALUES ($1, $2, $3, 'open', $4, $5)
                 ON CONFLICT (repo_id, title) DO NOTHING RETURNING id"
            )
            .bind(repo.id)
            .bind(title)
            .bind(description)
            .bind(due_at.as_deref())
            .bind(now()),
            fetch_optional
        )
        .context("create repository milestone")?;
        let id = created.ok_or(IssueMetadataError::MilestoneExists)?;
        tx.commit().await.context("commit repository milestone")?;
        Ok(id)
    }

    async fn begin_issue_metadata_change(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, IssueMetadataError> {
        // Issue metadata routes evaluate repository roles even on archived repositories.
        let (mut tx, _) = self
            .begin_repository_change(repo, actor, true, false)
            .await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(IssueMetadataError::CredentialChanged);
        }
        Ok(tx)
    }
}

fn display_timestamp(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned())
}
