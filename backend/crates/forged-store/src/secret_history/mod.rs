use anyhow::{Context, Result};
use serde::Serialize;

use crate::PipelineControlError;
use crate::lfs_write::{UploadTransaction, storage_query};

mod access;
mod worker;

const JOB_COLUMNS: &str = "repo_id, COALESCE(actor_id, 0) AS actor_id, generation, status,
    total_objects, checked_objects, skipped_objects, finding_count, reason, requested_at,
    snapshot_at, finished_at, cleanup_pending <> 0 AS cleanup_pending";
const PAGE_SIZE: usize = 50;
const AUDIT_FINDINGS_LIMIT: usize = 20;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SecretHistoryJob {
    #[serde(skip)]
    pub repo_id: i64,
    #[serde(skip)]
    pub actor_id: i64,
    pub generation: i64,
    pub status: String,
    pub total_objects: i64,
    pub checked_objects: i64,
    pub skipped_objects: i64,
    pub finding_count: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    pub requested_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub snapshot_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub finished_at: String,
    pub cleanup_pending: bool,
}

impl SecretHistoryJob {
    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running")
    }
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SecretHistoryFinding {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub object: String,
    pub rule: String,
    pub kind: String,
    pub line: i64,
}

#[derive(Debug, Serialize)]
pub struct SecretHistoryReport {
    #[serde(flatten)]
    pub job: SecretHistoryJob,
    pub complete: bool,
    pub findings: Vec<SecretHistoryFinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
pub struct SecretHistoryRepository {
    pub namespace: String,
    pub name: String,
    pub deleted: bool,
}

#[derive(Debug)]
pub enum SecretHistoryError {
    Repository(PipelineControlError),
    Unauthorized,
    Changed,
    InProgress,
    Unavailable(anyhow::Error),
}

impl From<PipelineControlError> for SecretHistoryError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for SecretHistoryError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

#[derive(Serialize)]
struct HistoryAuditDetail<'a> {
    origin: &'static str,
    outcome: &'static str,
    complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    findings: &'a [SecretHistoryFinding],
    #[serde(skip_serializing_if = "Option::is_none")]
    finding_count: Option<i64>,
}

impl<'a> HistoryAuditDetail<'a> {
    fn new(
        complete: bool,
        reason: Option<&'a str>,
        findings: &'a [SecretHistoryFinding],
        finding_count: Option<i64>,
    ) -> Self {
        Self {
            origin: "history",
            outcome: "scanned",
            complete,
            reason: reason.filter(|value| !value.is_empty()),
            findings,
            finding_count,
        }
    }
}

async fn history_findings(
    tx: &mut UploadTransaction,
    job: &SecretHistoryJob,
    after: &str,
    limit: usize,
) -> Result<Vec<SecretHistoryFinding>> {
    storage_query!(
        tx,
        sqlx::query_as(
            "SELECT object_id AS object, rule, kind, line FROM secret_history_findings
             WHERE repo_id = $1 AND generation = $2 AND object_id > $3
             ORDER BY object_id LIMIT $4"
        )
        .bind(job.repo_id)
        .bind(job.generation)
        .bind(after)
        .bind(limit as i64),
        fetch_all
    )
    .context("load historical secret scan findings")
}
