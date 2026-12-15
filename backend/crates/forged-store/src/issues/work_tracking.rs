use anyhow::Result;
use jiff::civil::Date;
use serde::Serialize;
use sqlx::AssertSqlSafe;

use super::{CAN_WRITE_DISCUSSION, IssuePlanningError as Error};
use crate::{
    AccountCredential, Identity, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::{VISIBLE_ORGANIZATION_REPOSITORY, VISIBLE_REPOSITORY_BY_ID},
};

#[derive(Serialize, sqlx::FromRow)]
pub struct Epic {
    id: i64,
    title: String,
    owner: String,
    name: String,
}

const EPIC_FIELDS: &str = "SELECT e.id, e.title, repo.name,
    CAST(COALESCE(o.name, u.username) AS TEXT) AS owner
    FROM epics e JOIN repos repo ON repo.id=e.repo_id
    JOIN users u ON u.id=repo.owner_id LEFT JOIN orgs o ON o.id=repo.org_id";

#[derive(Serialize, sqlx::FromRow)]
struct TimeEntry {
    id: i64,
    author: String,
    minutes: i64,
    worked_on: String,
    note: String,
    created_at: String,
}

#[derive(Serialize)]
pub struct IssueTime {
    estimate_minutes: i64,
    spent_minutes: i64,
    entries: Vec<TimeEntry>,
    epics: Vec<Epic>,
}

#[derive(Serialize, sqlx::FromRow)]
struct IssueRow {
    can_write: bool,
    owner: String,
    name: String,
    number: i64,
    title: String,
    state: String,
    estimate_minutes: i64,
    spent_minutes: i64,
}

#[derive(Serialize, sqlx::FromRow)]
struct Contributor {
    author: String,
    spent_minutes: i64,
}

#[derive(Serialize)]
pub struct TimeReport {
    issue_count: i64,
    closed_count: i64,
    estimate_minutes: i64,
    spent_minutes: i64,
    issues: Vec<IssueRow>,
    contributors: Vec<Contributor>,
}

#[derive(Default, serde::Deserialize)]
pub struct ReportFilter {
    pub epic_id: Option<i64>,
    pub from: Option<Date>,
    pub until: Option<Date>,
    pub offset: Option<i64>,
}

pub struct EpicIssue<'a> {
    pub epic_id: i64,
    pub repository: &'a ReadableRepository,
    pub number: i64,
    pub linked: bool,
}

pub enum TimeChange<'a> {
    Estimate(i64),
    Log {
        minutes: i64,
        worked_on: Date,
        note: &'a str,
    },
    Remove(i64),
}

impl Store {
    pub async fn repository_epics(&self, repo: i64, actor: i64) -> Result<Vec<Epic>> {
        let sql = format!(
            "{EPIC_FIELDS} WHERE e.repo_id IN ({VISIBLE_REPOSITORY_BY_ID}) ORDER BY e.id DESC"
        );
        Ok(issue_query!(
            self,
            sqlx::query_as(AssertSqlSafe(sql)).bind(repo).bind(actor),
            fetch_all
        )?)
    }

    pub async fn issue_time(
        &self,
        repo: i64,
        actor: i64,
        number: i64,
    ) -> Result<Option<IssueTime>> {
        let mut tx = self.issue_snapshot().await?;
        let sql = format!(
            "SELECT i.id, i.estimate_minutes FROM issues i
            WHERE i.repo_id IN ({VISIBLE_REPOSITORY_BY_ID}) AND i.number=$3"
        );
        let issue: Option<(i64, i64)> = storage_query!(
            &mut tx,
            sqlx::query_as(AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor)
                .bind(number),
            fetch_optional
        )?;
        let Some((id, estimate_minutes)) = issue else {
            return Ok(None);
        };
        let entries: Vec<TimeEntry> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT t.id, CAST(u.username AS TEXT) AS author, t.minutes,
                        t.worked_on, t.note, t.created_at
                 FROM issue_time_entries t JOIN users u ON u.id=t.user_id
                 WHERE t.issue_id=$1 ORDER BY t.worked_on DESC, t.id DESC"
            )
            .bind(id),
            fetch_all
        )?;
        let sql = format!(
            "{EPIC_FIELDS} JOIN epic_issues x ON x.epic_id=e.id
            WHERE x.issue_id=$1 AND EXISTS ({VISIBLE_ORGANIZATION_REPOSITORY}) ORDER BY e.id DESC"
        );
        let epics = storage_query!(
            &mut tx,
            sqlx::query_as(AssertSqlSafe(sql)).bind(id).bind(actor),
            fetch_all
        )?;
        tx.commit().await?;
        Ok(Some(IssueTime {
            estimate_minutes,
            spent_minutes: entries.iter().map(|e| e.minutes).sum(),
            entries,
            epics,
        }))
    }

    pub async fn time_report(
        &self,
        repo: i64,
        actor: i64,
        filter: ReportFilter,
    ) -> Result<TimeReport, Error> {
        let offset = filter.offset.unwrap_or_default();
        if offset < 0 || matches!((filter.from, filter.until), (Some(a), Some(b)) if a > b) {
            return Err(Error::Invalid("invalid report range"));
        }
        let mut tx = self.issue_snapshot().await?;
        // The anchor and every member repository must be readable in the same snapshot.
        let anchor = format!(
            "SELECT id FROM ({VISIBLE_REPOSITORY_BY_ID}) visible
            WHERE CAST($3 AS BIGINT) IS NULL OR EXISTS
            (SELECT 1 FROM epics e WHERE e.repo_id=visible.id AND e.id=$3)"
        );
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(AssertSqlSafe(anchor))
                .bind(repo)
                .bind(actor)
                .bind(filter.epic_id),
            fetch_optional
        )?
        .ok_or(Error::NotFound("report not found"))?;
        let scope = if filter.epic_id.is_some() {
            format!(
                "JOIN epic_issues x ON x.issue_id=i.id JOIN repos repo ON repo.id=i.repo_id
                WHERE x.epic_id=$1 AND EXISTS ({VISIBLE_ORGANIZATION_REPOSITORY})"
            )
        } else {
            format!("WHERE i.repo_id IN ({VISIBLE_REPOSITORY_BY_ID})")
        };
        let cte = format!(
            "WITH members AS (
            SELECT i.id, i.repo_id, i.state, i.estimate_minutes FROM issues i {scope}
        )"
        );
        let from = filter.from.map(|d| d.to_string());
        let until = filter.until.map(|d| d.to_string());
        let range = "t.worked_on >= COALESCE($3,'') AND t.worked_on <= COALESCE($4,'9999-12-31')";
        let key = filter.epic_id.unwrap_or(repo);
        let totals = format!(
            "{cte} SELECT COUNT(*), COUNT(*) FILTER (WHERE state='closed'),
            CAST(COALESCE(SUM(estimate_minutes),0) AS BIGINT) FROM members"
        );
        let (issue_count, closed_count, estimate_minutes) = storage_query!(
            &mut tx,
            sqlx::query_as(AssertSqlSafe(totals)).bind(key).bind(actor),
            fetch_one
        )?;
        let grouped = format!("{cte}
            SELECT CAST(u.username AS TEXT) AS author, CAST(SUM(t.minutes) AS BIGINT) AS spent_minutes
            FROM members m JOIN issue_time_entries t ON t.issue_id=m.id JOIN users u ON u.id=t.user_id
            WHERE {range} GROUP BY u.id, u.username ORDER BY spent_minutes DESC, author");
        let contributors: Vec<Contributor> = storage_query!(
            &mut tx,
            sqlx::query_as(AssertSqlSafe(grouped))
                .bind(key)
                .bind(actor)
                .bind(from.as_deref())
                .bind(until.as_deref()),
            fetch_all
        )?;
        let rows = format!("{cte} SELECT CAST(COALESCE(o.name,repo_owner.username) AS TEXT) AS owner,
            COALESCE(r.is_archived=0 AND {CAN_WRITE_DISCUSSION}, FALSE) AS can_write,
            r.name, i.number, i.title, i.state, i.estimate_minutes,
            CAST(COALESCE((SELECT SUM(t.minutes) FROM issue_time_entries t WHERE t.issue_id=i.id AND {range}),0) AS BIGINT) AS spent_minutes
            FROM members visible JOIN issues i ON i.id=visible.id JOIN repos r ON r.id=visible.repo_id
            JOIN users repo_owner ON repo_owner.id=r.owner_id LEFT JOIN orgs o ON o.id=r.org_id
            JOIN users u ON u.id=$2
            LEFT JOIN org_members m ON m.org_id=r.org_id AND m.user_id=u.id
            LEFT JOIN repo_collaborators c ON c.repo_id=r.id AND c.user_id=u.id
            ORDER BY i.id DESC LIMIT 50 OFFSET $5");
        let issues = storage_query!(
            &mut tx,
            sqlx::query_as(AssertSqlSafe(rows))
                .bind(key)
                .bind(actor)
                .bind(from.as_deref())
                .bind(until.as_deref())
                .bind(offset),
            fetch_all
        )?;
        tx.commit().await?;
        Ok(TimeReport {
            issue_count,
            closed_count,
            estimate_minutes,
            spent_minutes: contributors.iter().map(|c| c.spent_minutes).sum(),
            issues,
            contributors,
        })
    }

    async fn begin_work_change(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, Error> {
        let (mut tx, _) = self
            .begin_repository_change(repo, actor, false, false)
            .await
            .map_err(Error::Repository)?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(Error::CredentialChanged);
        }
        Ok(tx)
    }

    pub async fn create_epic(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        title: &str,
    ) -> Result<i64, Error> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > 200 || title.chars().any(char::is_control) {
            return Err(Error::Invalid("invalid epic title"));
        }
        let mut tx = self.begin_work_change(repo, actor, credential).await?;
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO epics (repo_id,title,created_at) VALUES ($1,$2,$3)
             ON CONFLICT (repo_id,title) DO NOTHING RETURNING id"
            )
            .bind(repo.id)
            .bind(title)
            .bind(now()),
            fetch_optional
        )?
        .ok_or(Error::Invalid("epic already exists"))?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn set_epic_issue(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        link: EpicIssue<'_>,
    ) -> Result<(), Error> {
        // Acquire repository locks in one order even for reciprocal cross-project links.
        let (first, second) = if repo.id <= link.repository.id {
            (repo, link.repository)
        } else {
            (link.repository, repo)
        };
        let mut tx = self.begin_work_change(first, actor, credential).await?;
        if first.id != second.id {
            tx.lock_repository_change(second.id)
                .await
                .map_err(Error::Repository)?;
            tx.authorize_repository_change(second, actor, false)
                .await
                .map_err(Error::Repository)?;
        }
        storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>("SELECT id FROM epics WHERE repo_id=$1 AND id=$2")
                .bind(repo.id)
                .bind(link.epic_id),
            fetch_optional
        )?
        .ok_or(Error::NotFound("epic not found"))?;
        let issue = issue_id(&mut tx, link.repository.id, link.number).await?;
        let sql = if link.linked {
            "INSERT INTO epic_issues (epic_id,issue_id) VALUES ($1,$2) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM epic_issues WHERE epic_id=$1 AND issue_id=$2"
        };
        storage_query!(
            &mut tx,
            sqlx::query(sql).bind(link.epic_id).bind(issue),
            execute
        )?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn change_issue_time(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        number: i64,
        change: TimeChange<'_>,
    ) -> Result<(), Error> {
        let mut tx = self.begin_work_change(repo, actor, credential).await?;
        let id = issue_id(&mut tx, repo.id, number).await?;
        match change {
            TimeChange::Estimate(minutes) => {
                if !(0..=5_256_000).contains(&minutes) {
                    return Err(Error::Invalid("invalid estimate"));
                }
                storage_query!(
                    &mut tx,
                    sqlx::query("UPDATE issues SET estimate_minutes=$2, updated_at=$3 WHERE id=$1")
                        .bind(id)
                        .bind(minutes)
                        .bind(now()),
                    execute
                )?;
                return Ok(tx.commit().await?);
            }
            TimeChange::Log {
                minutes,
                worked_on,
                note,
            } => {
                if !(1..=1440).contains(&minutes)
                    || worked_on.year() <= 0
                    || note.chars().count() > 500
                    || note.contains('\0')
                {
                    return Err(Error::Invalid("invalid time entry"));
                }
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "INSERT INTO issue_time_entries
                            (issue_id,user_id,minutes,worked_on,note,created_at)
                         VALUES ($1,$2,$3,$4,$5,$6)"
                    )
                    .bind(id)
                    .bind(actor.id)
                    .bind(minutes)
                    .bind(worked_on.to_string())
                    .bind(note.trim())
                    .bind(now()),
                    execute
                )?;
            }
            TimeChange::Remove(entry) => {
                storage_query!(
                    &mut tx,
                    sqlx::query_scalar::<_, i64>(
                        "DELETE FROM issue_time_entries
                         WHERE issue_id=$1 AND user_id=$2 AND id=$3 RETURNING id"
                    )
                    .bind(id)
                    .bind(actor.id)
                    .bind(entry),
                    fetch_optional
                )?
                .ok_or(Error::NotFound("entry not found"))?;
            }
        }
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE issues SET updated_at=$2 WHERE id=$1")
                .bind(id)
                .bind(now()),
            execute
        )?;
        tx.commit().await?;
        Ok(())
    }
}

async fn issue_id(tx: &mut UploadTransaction, repo: i64, number: i64) -> Result<i64, Error> {
    storage_query!(
        tx,
        sqlx::query_scalar("SELECT id FROM issues WHERE repo_id=$1 AND number=$2")
            .bind(repo)
            .bind(number),
        fetch_optional
    )?
    .ok_or(Error::NotFound("issue not found"))
}

#[cfg(test)]
mod tests;
