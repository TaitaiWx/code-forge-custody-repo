mod management;
mod worker;

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{PipelineControlError, ReadableRepository};

const VIEW_COLUMNS: &str = "id, url, username, credential <> '' AS has_credential,
    enabled <> 0 AS enabled, prune_deleted <> 0 AS prune_deleted,
    overwrite_diverged <> 0 AS overwrite_diverged, status, last_error,
    last_started_at, last_success_at, due_at_ms AS next_run_at_ms";

#[derive(sqlx::FromRow)]
pub struct PushMirrorConfig {
    pub url: String,
    pub username: String,
    pub credential: String,
    pub enabled: bool,
    pub prune_deleted: bool,
    pub overwrite_diverged: bool,
}

pub struct PushMirror {
    pub id: i64,
    pub repo_id: i64,
    pub config: PushMirrorConfig,
    pub next_run_at_ms: i64,
    pub generation: i64,
    pub failures: i64,
    pub synced_refs: BTreeMap<String, String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PushMirrorView {
    pub id: i64,
    pub url: String,
    pub username: String,
    pub has_credential: bool,
    pub enabled: bool,
    pub prune_deleted: bool,
    pub overwrite_diverged: bool,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_started_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_success_at: String,
    pub next_run_at_ms: i64,
}

#[derive(sqlx::FromRow)]
pub struct PushMirrorWork {
    pub id: i64,
    pub repo_id: i64,
}

#[derive(sqlx::FromRow)]
pub struct PushMirrorSource {
    #[sqlx(flatten)]
    pub repository: ReadableRepository,
    pub personal_owner_id: Option<i64>,
}

#[derive(Debug)]
pub enum PushMirrorError {
    Repository(PipelineControlError),
    Unauthorized,
    NotFound,
    Limit,
    Exists,
    Inactive,
}

impl From<PipelineControlError> for PushMirrorError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for PushMirrorError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}
