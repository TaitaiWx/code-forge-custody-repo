use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use forged_store::{PipelineHistoryFilter, PipelineHistoryRow};
use serde::{Deserialize, Serialize};

use super::{PipelineDto, RepositoryState, api_error, private_response, read_error};

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct HistoryQuery {
    owner: String,
    repository: String,
    commit: String,
    status: String,
    before: Option<i64>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct Entry {
    #[serde(flatten)]
    pipeline: PipelineDto,
    owner: String,
    repository: String,
    jobs_total: i64,
    jobs_finished: i64,
    focus_job_id: Option<i64>,
    focus_job_name: Option<String>,
}

impl From<PipelineHistoryRow> for Entry {
    fn from(row: PipelineHistoryRow) -> Self {
        Self {
            pipeline: row.run.into(),
            owner: row.owner,
            repository: row.repository,
            jobs_total: row.jobs_total,
            jobs_finished: row.jobs_finished,
            focus_job_id: row.focus_job_id,
            focus_job_name: row.focus_job_name,
        }
    }
}

#[derive(Serialize)]
struct Page {
    items: Vec<Entry>,
    next: Option<i64>,
}

pub(super) async fn list(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, Response> {
    let user = state
        .authentication
        .identify(&headers, false)
        .await
        .map_err(IntoResponse::into_response)?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let limit = query.limit.unwrap_or(25);
    if !(1..=100).contains(&limit)
        || query.before.is_some_and(|id| id <= 0)
        || !matches!(
            query.status.as_str(),
            "" | "active"
                | "pending"
                | "running"
                | "awaiting_approval"
                | "success"
                | "failure"
                | "canceled"
                | "skipped"
        )
        || (!query.commit.is_empty()
            && (!matches!(query.commit.len(), 40 | 64)
                || !query.commit.bytes().all(|c| c.is_ascii_hexdigit())))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid pipeline filter",
        ));
    }
    let filter = PipelineHistoryFilter {
        owner: query.owner,
        repository: query.repository,
        commit: query.commit.to_ascii_lowercase(),
        status: query.status,
        before: query.before,
    };
    let mut rows = state
        .store
        .pipeline_history(user.id, &filter, limit + 1)
        .await
        .map_err(|error| read_error(error, "could not load pipeline history"))?;
    let next = if rows.len() > limit as usize {
        rows.pop();
        rows.last().map(|row| row.run.id)
    } else {
        None
    };
    Ok(private_response(
        Json(Page {
            items: rows.into_iter().map(Entry::from).collect(),
            next,
        })
        .into_response(),
    ))
}
