use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};

const BOARD_FIELDS: &str = "id, repo_id, name, description, created_at, updated_at";
const INSERT_COLUMN: &str = "INSERT INTO issue_board_columns
    (board_id, title, label_id, state, position, created_at)
    VALUES ($1, $2, $3, $4, $5, $6)
    RETURNING id, board_id, title, label_id, state, position, created_at";

#[derive(Serialize, sqlx::FromRow)]
pub struct IssueBoard {
    id: i64,
    repo_id: i64,
    name: String,
    description: String,
    #[serde(serialize_with = "timestamp")]
    created_at: String,
    #[serde(serialize_with = "timestamp")]
    updated_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct IssueBoardColumn {
    id: i64,
    board_id: i64,
    title: String,
    label_id: Option<i64>,
    state: String,
    position: i64,
    #[serde(serialize_with = "timestamp")]
    created_at: String,
}

#[derive(Serialize)]
pub struct IssueBoardDetail {
    board: IssueBoard,
    columns: Vec<IssueBoardColumnDetail>,
}

#[derive(Serialize)]
struct IssueBoardColumnDetail {
    column: IssueBoardColumn,
    issues: Vec<IssueBoardIssue>,
}

#[derive(Serialize, sqlx::FromRow)]
struct IssueBoardIssue {
    id: i64,
    number: i64,
    title: String,
    state: String,
    author: String,
}

#[derive(sqlx::FromRow)]
struct ColumnIssue {
    column_id: i64,
    #[sqlx(flatten)]
    issue: IssueBoardIssue,
}

pub struct NewIssueBoardColumn<'a> {
    pub title: &'a str,
    pub label_id: Option<i64>,
    pub state: &'a str,
    pub position: i64,
}

pub struct IssueBoardCardPlacement {
    pub column_id: i64,
    pub issue_id: i64,
    pub position: f64,
}

#[derive(Debug)]
pub enum IssueBoardError {
    Repository(PipelineControlError),
    CredentialChanged,
    NotFound(&'static str),
    Invalid(&'static str),
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for IssueBoardError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for IssueBoardError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

impl Store {
    pub async fn list_issue_boards(&self, repo_id: i64, actor_id: i64) -> Result<Vec<IssueBoard>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT {BOARD_FIELDS} FROM issue_boards
             WHERE repo_id IN (SELECT id FROM visible_repo) ORDER BY name"
        );
        macro_rules! list {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo_id)
                    .bind(actor_id)
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => list!(pool),
            Pool::Postgres(pool) => list!(pool),
        }
        .context("list repository issue boards")
    }

    pub async fn issue_board(
        &self,
        repo_id: i64,
        actor_id: i64,
        board_id: i64,
    ) -> Result<Option<IssueBoardDetail>> {
        // A board detail sees one version of the board, its columns, and the issues.
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT {BOARD_FIELDS} FROM issue_boards
             WHERE repo_id IN (SELECT id FROM visible_repo) AND id = $3"
        );
        let board: Option<IssueBoard> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(actor_id)
                .bind(board_id),
            fetch_optional
        )
        .context("load repository issue board")?;
        let Some(board) = board else {
            return Ok(None);
        };
        // Old rows can contain a reference to a label in another repository.
        let columns: Vec<IssueBoardColumn> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT c.id, c.board_id, c.title, l.id AS label_id, c.state,
                        c.position, c.created_at
                 FROM issue_board_columns c
                 LEFT JOIN labels l ON l.id = c.label_id AND l.repo_id = $1
                 WHERE c.board_id = $2 ORDER BY c.position, c.id"
            )
            .bind(repo_id)
            .bind(board_id),
            fetch_all
        )
        .context("load issue board columns")?;
        let rows: Vec<ColumnIssue> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "WITH board_columns AS (
                     SELECT id, label_id, state FROM issue_board_columns WHERE board_id = $2
                 ), members AS (
                     SELECT c.id AS column_id, il.issue_id,
                            CAST(0 AS DOUBLE PRECISION) AS position, CAST(0 AS BIGINT) AS card_id
                     FROM board_columns c
                     JOIN labels l ON l.id = c.label_id AND l.repo_id = $1
                     JOIN issues i ON i.repo_id = $1
                     JOIN issue_labels il ON il.issue_id = i.id AND il.label_id = l.id
                     UNION ALL
                     SELECT c.id, i.id, 0, 0
                     FROM board_columns c JOIN issues i ON i.repo_id = $1 AND i.state = c.state
                     WHERE c.label_id IS NULL AND c.state <> ''
                     UNION ALL
                     SELECT c.id, card.issue_id, card.position, card.id
                     FROM board_columns c
                     JOIN issue_board_cards card ON card.column_id = c.id AND card.board_id = $2
                     WHERE c.label_id IS NULL AND c.state = ''
                 )
                 SELECT m.column_id, i.id, i.number, i.title, i.state,
                        COALESCE(i.github_author, CAST(u.username AS TEXT), '') AS author
                 FROM members m
                 JOIN issues i ON i.id = m.issue_id AND i.repo_id = $1
                 LEFT JOIN users u ON u.id = i.author_id
                 ORDER BY m.column_id, m.position, m.card_id, i.number DESC"
            )
            .bind(repo_id)
            .bind(board_id),
            fetch_all
        )
        .context("load issue board column membership")?;
        tx.commit().await?;

        let mut issues: HashMap<i64, Vec<IssueBoardIssue>> = HashMap::new();
        for row in rows {
            issues.entry(row.column_id).or_default().push(row.issue);
        }
        let columns = columns
            .into_iter()
            .map(|column| IssueBoardColumnDetail {
                issues: issues.remove(&column.id).unwrap_or_default(),
                column,
            })
            .collect();
        Ok(Some(IssueBoardDetail { board, columns }))
    }

    pub async fn create_issue_board(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        name: &str,
        description: &str,
        seed_default: bool,
    ) -> Result<IssueBoard, IssueBoardError> {
        let mut tx = self
            .begin_board_write(repository, actor, credential)
            .await?;
        if name.is_empty() {
            return Err(IssueBoardError::Invalid("name required"));
        }
        let at = now();
        let sql = format!(
            "INSERT INTO issue_boards (repo_id, name, description, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $4)
             ON CONFLICT (repo_id, name) DO NOTHING RETURNING {BOARD_FIELDS}"
        );
        let board: IssueBoard = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repository.id)
                .bind(name)
                .bind(description)
                .bind(&at),
            fetch_optional
        )
        .context("insert issue board")?
        .ok_or(IssueBoardError::Invalid(
            "a board with that name already exists",
        ))?;
        if seed_default {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO issue_board_columns (board_id, title, state, position, created_at)
                     VALUES ($1, 'Backlog', 'open', 0, $2), ($1, 'Doing', '', 1, $2),
                            ($1, 'Done', 'closed', 2, $2)"
                )
                .bind(board.id)
                .bind(&at),
                execute
            )
            .context("seed issue board columns")?;
        }
        tx.commit().await?;
        Ok(board)
    }

    pub async fn delete_issue_board(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        board_id: i64,
    ) -> Result<(), IssueBoardError> {
        let mut tx = self
            .begin_board_write(repository, actor, credential)
            .await?;
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(
                "DELETE FROM issue_boards WHERE repo_id = $1 AND id = $2 RETURNING id"
            )
            .bind(repository.id)
            .bind(board_id),
            fetch_optional
        )
        .context("delete repository issue board")?
        .ok_or(IssueBoardError::NotFound("board not found"))?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn add_issue_board_column(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        board_id: i64,
        column: NewIssueBoardColumn<'_>,
    ) -> Result<IssueBoardColumn, IssueBoardError> {
        let mut tx = self
            .begin_board_write(repository, actor, credential)
            .await?;
        if column.title.is_empty() {
            return Err(IssueBoardError::Invalid("title required"));
        }
        if !matches!(column.state, "" | "open" | "closed") {
            return Err(IssueBoardError::Invalid(
                "state must be one of: '', open, closed",
            ));
        }
        if column.label_id.is_some() && !column.state.is_empty() {
            return Err(IssueBoardError::Invalid(
                "column cannot have both label_id and state",
            ));
        }
        lock_board(&mut tx, repository.id, board_id).await?;
        if let Some(label_id) = column.label_id {
            let sql = tx.locking_sql(
                "SELECT id FROM labels WHERE repo_id = $1 AND id = $2",
                "SELECT id FROM labels WHERE repo_id = $1 AND id = $2 FOR SHARE",
            );
            storage_query!(
                &mut tx,
                sqlx::query_scalar::<_, i64>(sql)
                    .bind(repository.id)
                    .bind(label_id),
                fetch_optional
            )
            .context("validate issue board column label")?
            .ok_or(IssueBoardError::Invalid(
                "label not found in this repository",
            ))?;
        }
        let saved = storage_query!(
            &mut tx,
            sqlx::query_as(INSERT_COLUMN)
                .bind(board_id)
                .bind(column.title)
                .bind(column.label_id)
                .bind(column.state)
                .bind(column.position)
                .bind(now()),
            fetch_one
        )
        .context("insert issue board column")?;
        tx.commit().await?;
        Ok(saved)
    }

    pub async fn delete_issue_board_column(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        board_id: i64,
        column_id: i64,
    ) -> Result<(), IssueBoardError> {
        let mut tx = self
            .begin_board_write(repository, actor, credential)
            .await?;
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(
                "DELETE FROM issue_board_columns WHERE board_id = $2 AND id = $3
                 AND EXISTS (SELECT 1 FROM issue_boards WHERE repo_id = $1 AND id = $2)
                 RETURNING id"
            )
            .bind(repository.id)
            .bind(board_id)
            .bind(column_id),
            fetch_optional
        )
        .context("delete issue board column")?
        .ok_or(IssueBoardError::NotFound("column not found"))?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn place_issue_board_card(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        board_id: i64,
        card: IssueBoardCardPlacement,
    ) -> Result<(), IssueBoardError> {
        let mut tx = self
            .begin_board_write(repository, actor, credential)
            .await?;
        if card.column_id <= 0 || card.issue_id <= 0 {
            return Err(IssueBoardError::Invalid("column_id and issue_id required"));
        }
        if !card.position.is_finite() {
            return Err(IssueBoardError::Invalid("invalid position"));
        }
        lock_board(&mut tx, repository.id, board_id).await?;
        let scope = "SELECT c.id FROM issue_board_columns c
                     JOIN issues i ON i.id = $3 AND i.repo_id = $4
                     WHERE c.id = $1 AND c.board_id = $2";
        let lock = tx.locking_sql("", " FOR SHARE OF c, i");
        let sql = format!("{scope}{lock}");
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                .bind(card.column_id)
                .bind(board_id)
                .bind(card.issue_id)
                .bind(repository.id),
            fetch_optional
        )
        .context("validate issue board card scope")?
        .ok_or(IssueBoardError::NotFound("column or issue not found"))?;

        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO issue_board_cards (board_id, column_id, issue_id, position, updated_at)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (board_id, issue_id) DO UPDATE SET column_id = excluded.column_id,
                    position = excluded.position, updated_at = excluded.updated_at"
            )
            .bind(board_id)
            .bind(card.column_id)
            .bind(card.issue_id)
            .bind(card.position)
            .bind(now()),
            execute
        )
        .context("place issue board card")?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn remove_issue_board_card(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        board_id: i64,
        issue_id: i64,
    ) -> Result<(), IssueBoardError> {
        let mut tx = self
            .begin_board_write(repository, actor, credential)
            .await?;
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(
                "DELETE FROM issue_board_cards WHERE board_id = $2 AND issue_id = $3
                 AND EXISTS (SELECT 1 FROM issue_boards WHERE repo_id = $1 AND id = $2)
                 AND EXISTS (SELECT 1 FROM issues WHERE repo_id = $1 AND id = $3)
                 RETURNING id"
            )
            .bind(repository.id)
            .bind(board_id)
            .bind(issue_id),
            fetch_optional
        )
        .context("remove issue board card")?
        .ok_or(IssueBoardError::NotFound("card not found"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn begin_board_write(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, IssueBoardError> {
        let (mut tx, _) = self
            .begin_repository_change(repository, actor, true, false)
            .await
            .map_err(IssueBoardError::Repository)?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(IssueBoardError::CredentialChanged);
        }
        Ok(tx)
    }
}

async fn lock_board(
    tx: &mut UploadTransaction,
    repo_id: i64,
    board_id: i64,
) -> Result<(), IssueBoardError> {
    let sql = tx.locking_sql(
        "SELECT id FROM issue_boards WHERE repo_id = $1 AND id = $2",
        "SELECT id FROM issue_boards WHERE repo_id = $1 AND id = $2 FOR SHARE",
    );
    storage_query!(
        tx,
        sqlx::query_scalar::<_, i64>(sql)
            .bind(repo_id)
            .bind(board_id),
        fetch_optional
    )
    .context("lock repository issue board")?
    .ok_or(IssueBoardError::NotFound("board not found"))?;
    Ok(())
}

fn timestamp<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let Ok(value) = DateTime::parse_from_rfc3339(value) else {
        return serializer.serialize_str("0001-01-01T00:00:00Z");
    };
    let value = value
        .with_timezone(&Utc)
        .format("%Y-%m-%dT%H:%M:%S%.9f")
        .to_string();
    serializer.serialize_str(&format!(
        "{}Z",
        value.trim_end_matches('0').trim_end_matches('.')
    ))
}
