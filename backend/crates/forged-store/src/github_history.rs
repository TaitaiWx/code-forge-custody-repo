use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;

use crate::{
    AccountCredential, Identity, PipelineControlError, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    issues::allocate_issue_number,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::lifecycle::next_pull_request_number,
    repository_tag_write::check_tag_write_access,
};

#[derive(Deserialize)]
pub struct GithubHistory {
    pub source: String,
    pub items: Vec<GithubItem>,
}

#[derive(Deserialize)]
pub struct GithubItem {
    pub author: String,
    pub created_at: DateTime<Utc>,
    pub body: Option<String>,
    #[serde(flatten)]
    pub record: Record,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    Issue {
        number: i64,
        title: String,
        updated_at: DateTime<Utc>,
        closed_at: Option<DateTime<Utc>>,
        pull: Option<Pull>,
    },
    Comment {
        number: i64,
        id: i64,
        #[serde(default)]
        inline: bool,
    },
    Release {
        id: i64,
        tag: String,
        name: Option<String>,
        updated_at: DateTime<Utc>,
        draft: bool,
        prerelease: bool,
    },
}

#[derive(Deserialize)]
pub struct Pull {
    pub head: String,
    pub base: String,
    pub base_sha: String,
    pub head_sha: String,
    pub draft: bool,
    pub merge_commit: Option<String>,
}

#[derive(Debug)]
pub enum GithubImportError {
    Access(PipelineControlError),
    Conflict,
}

impl From<PipelineControlError> for GithubImportError {
    fn from(err: PipelineControlError) -> Self {
        Self::Access(err)
    }
}

impl From<anyhow::Error> for GithubImportError {
    fn from(err: anyhow::Error) -> Self {
        Self::Access(err.into())
    }
}

impl From<sqlx::Error> for GithubImportError {
    fn from(err: sqlx::Error) -> Self {
        Self::Access(err.into())
    }
}

type Result<T> = std::result::Result<T, GithubImportError>;

fn timestamp(value: &DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

impl Store {
    pub async fn import_github_history(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        input: &GithubHistory,
    ) -> Result<usize> {
        let (mut tx, admin) = self
            .begin_repository_change(repository, actor, false, false)
            .await?;
        if !admin || !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(PipelineControlError::Forbidden.into());
        }
        let mut added = 0;
        for item in &input.items {
            added += usize::from(
                item.insert(&mut tx, repository.id, actor.id, &input.source)
                    .await?,
            );
        }
        tx.commit().await?;
        Ok(added)
    }
}

impl GithubItem {
    async fn insert(
        &self,
        tx: &mut UploadTransaction,
        repo: i64,
        actor: i64,
        source: &str,
    ) -> Result<bool> {
        let author = format!("github:{}", self.author);
        let body = self.body.as_deref().unwrap_or("");
        let created = timestamp(&self.created_at);
        match &self.record {
            Record::Issue {
                number,
                title,
                closed_at,
                updated_at,
                pull,
            } => {
                let key = format!("{source}#{number}");
                let (table, counter) = if pull.is_some() {
                    ("pull_requests", "next_pr")
                } else {
                    ("issues", "next_issue")
                };
                let lookup = format!(
                    "SELECT number, github_key FROM {table} WHERE repo_id = $1 AND (github_key = $2 OR number = $3)"
                );
                let existing: Vec<(i64, Option<String>)> = storage_query!(
                    &mut *tx,
                    sqlx::query_as(sqlx::AssertSqlSafe(lookup))
                        .bind(repo)
                        .bind(&key)
                        .bind(number),
                    fetch_all
                )?;
                if existing.iter().any(|(_, k)| k.as_ref() == Some(&key)) {
                    return Ok(false);
                }
                let local = if existing.is_empty() {
                    let reserve = format!(
                        "INSERT INTO repo_counters (repo_id, {counter}) VALUES ($1, $2)
                        ON CONFLICT (repo_id) DO UPDATE SET {counter} = excluded.{counter}
                        WHERE repo_counters.{counter} < excluded.{counter}"
                    );
                    storage_query!(
                        &mut *tx,
                        sqlx::query(sqlx::AssertSqlSafe(reserve))
                            .bind(repo)
                            .bind(number + 1),
                        execute
                    )?;
                    *number
                } else if pull.is_some() {
                    next_pull_request_number(tx, repo).await?
                } else {
                    allocate_issue_number(tx, repo).await?
                };
                let state = if closed_at.is_some() {
                    "closed"
                } else {
                    "open"
                };
                let updated = timestamp(updated_at);
                let closed = closed_at.as_ref().map(timestamp);
                if let Some(pr) = pull {
                    let state = if pr.merge_commit.is_some() {
                        "merged"
                    } else {
                        state
                    };
                    storage_query!(tx, sqlx::query(
                        "INSERT INTO pull_requests (repo_id, number, title, description, state, author_id,
                         created_at, updated_at, closed_at, github_key, github_author, source_branch,
                         target_branch, is_draft, merge_commit, github_base_sha, github_head_sha)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)")
                        .bind(repo).bind(local).bind(title).bind(body).bind(state).bind(actor)
                        .bind(created).bind(updated).bind(closed).bind(key).bind(author)
                        .bind(&pr.head).bind(&pr.base).bind(i64::from(pr.draft)).bind(&pr.merge_commit)
                        .bind(&pr.base_sha).bind(&pr.head_sha), execute)?;
                } else {
                    storage_query!(tx, sqlx::query(
                        "INSERT INTO issues (repo_id, number, title, description, state, author_id,
                         created_at, updated_at, closed_at, github_key, github_author)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
                        .bind(repo).bind(local).bind(title).bind(body).bind(state).bind(actor)
                        .bind(created).bind(updated).bind(closed).bind(key).bind(author), execute)?;
                }
                Ok(true)
            }
            Record::Comment { number, id, inline } => {
                let parent_key = format!("{source}#{number}");
                let parent: Option<(i64, i64)> = storage_query!(&mut *tx, sqlx::query_as(
                    "SELECT id, CAST(0 AS BIGINT) FROM issues WHERE repo_id=$1 AND github_key=$2
                     UNION ALL SELECT id, CAST(1 AS BIGINT) FROM pull_requests WHERE repo_id=$1 AND github_key=$2")
                    .bind(repo).bind(&parent_key), fetch_optional)?;
                let (parent, is_pr) = parent.ok_or(GithubImportError::Conflict)?;
                let sql = if is_pr == 1 {
                    "INSERT INTO pr_comments (pr_id, author_id, body, created_at, github_key, github_author)
                     VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING RETURNING id"
                } else {
                    "INSERT INTO issue_comments (issue_id, author_id, body, created_at, github_key, github_author)
                     VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING RETURNING id"
                };
                let key = format!("{parent_key}/{inline}/{id}");
                let inserted: Option<i64> = storage_query!(
                    tx,
                    sqlx::query_scalar(sql)
                        .bind(parent)
                        .bind(actor)
                        .bind(body)
                        .bind(created)
                        .bind(key)
                        .bind(author),
                    fetch_optional
                )?;
                Ok(inserted.is_some())
            }
            Record::Release {
                id,
                tag,
                name,
                updated_at,
                draft,
                prerelease,
            } => {
                check_tag_write_access(tx, repo, tag, true).await?;
                let key = format!("{source}/releases/{id}");
                let existing: Option<(String, Option<String>)> = storage_query!(&mut *tx,
                    sqlx::query_as("SELECT tag, github_key FROM releases WHERE repo_id=$1 AND (tag=$2 OR github_key=$3)")
                    .bind(repo).bind(tag).bind(&key), fetch_optional)?;
                if let Some((local, origin)) = existing {
                    return if local == *tag && origin.as_ref() == Some(&key) {
                        Ok(false)
                    } else {
                        Err(GithubImportError::Conflict)
                    };
                }
                storage_query!(
                    tx,
                    sqlx::query(
                        "INSERT INTO releases (repo_id, tag, name, body, is_draft, is_prerelease,
                        author_id, created_at, updated_at, github_key, github_author)
                        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"
                    )
                    .bind(repo)
                    .bind(tag)
                    .bind(name.as_deref().unwrap_or(tag))
                    .bind(body)
                    .bind(i64::from(*draft))
                    .bind(i64::from(*prerelease))
                    .bind(actor)
                    .bind(created)
                    .bind(timestamp(updated_at))
                    .bind(key)
                    .bind(author),
                    execute
                )?;
                Ok(true)
            }
        }
    }
}
