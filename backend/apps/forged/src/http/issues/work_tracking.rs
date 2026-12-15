use axum::{
    Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, put},
};
use forged_store::work_tracking::{EpicIssue, ReportFilter, TimeChange};
use jiff::civil::Date;
use serde::Deserialize;

use super::{
    boards::{authorize_write, identify, planning_error},
    json_response, unavailable,
};
use crate::http::{api_error, private_response, read_json, repository::RepositoryState};

const MAX_BODY: usize = 8192;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut epics = get(list_epics);
    let mut time = get(issue_time);
    let mut routes = Router::new();
    if writes {
        epics = epics.post(create_epic);
        time = time.post(log_time);
        routes = routes
            .route(
                "/api/repos/{owner}/{name}/epics/{epic_id}/issues",
                put(link_issue),
            )
            .route(
                "/api/repos/{owner}/{name}/issues/{number}/estimate",
                put(estimate),
            )
            .route(
                "/api/repos/{owner}/{name}/issues/{number}/time/{entry_id}",
                delete(remove_time),
            );
    }
    routes
        .route("/api/repos/{owner}/{name}/epics", epics)
        .route("/api/repos/{owner}/{name}/issues/{number}/time", time)
        .route("/api/repos/{owner}/{name}/time-report", get(report))
}

async fn read_scope(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(i64, i64), Response> {
    let (actor, _) = identify(state, headers).await?;
    let repo = state.lookup(owner, name, Some(actor.id), false).await?;
    Ok((repo.id, actor.id))
}

async fn list_epics(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = read_scope(&state, &headers, &owner, &name).await?;
    let epics = state
        .store
        .repository_epics(repo, actor)
        .await
        .map_err(unavailable)?;
    Ok(json_response(StatusCode::OK, epics))
}

#[derive(Deserialize)]
struct NewEpic {
    title: String,
}

async fn create_epic(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let input: NewEpic = read_json(request, MAX_BODY).await?;
    let id = state
        .store
        .create_epic(&repo, &actor, credential, &input.title)
        .await
        .map_err(|error| planning_error(error, unavailable))?;
    Ok(json_response(
        StatusCode::CREATED,
        serde_json::json!({"id":id}),
    ))
}

#[derive(Deserialize)]
struct LinkIssue {
    owner: String,
    name: String,
    number: i64,
    linked: bool,
}

async fn link_issue(
    State(state): State<RepositoryState>,
    Path((owner, name, epic_id)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    if !repo.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let input: LinkIssue = read_json(request, MAX_BODY).await?;
    if input.owner.contains('\0') || input.name.contains('\0') || input.number < 1 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid issue reference",
        ));
    }
    let target = state
        .lookup(&input.owner, &input.name, Some(actor.id), false)
        .await
        .map_err(|response| {
            if response.status() == StatusCode::FORBIDDEN {
                api_error(StatusCode::NOT_FOUND, "repo not found")
            } else {
                response
            }
        })?;
    state
        .store
        .set_epic_issue(
            &repo,
            &actor,
            credential,
            EpicIssue {
                epic_id,
                repository: &target,
                number: input.number,
                linked: input.linked,
            },
        )
        .await
        .map_err(|error| planning_error(error, unavailable))?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn report(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(filter): Query<ReportFilter>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = read_scope(&state, &headers, &owner, &name).await?;
    let report = state
        .store
        .time_report(repo, actor, filter)
        .await
        .map_err(|error| planning_error(error, unavailable))?;
    Ok(json_response(StatusCode::OK, report))
}

async fn issue_time(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = read_scope(&state, &headers, &owner, &name).await?;
    let time = state
        .store
        .issue_time(repo, actor, number)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "issue not found"))?;
    Ok(json_response(StatusCode::OK, time))
}

#[derive(Deserialize)]
struct Estimate {
    minutes: i64,
}

async fn estimate(
    State(state): State<RepositoryState>,
    Path(path): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input: Estimate = read_json(request, MAX_BODY).await?;
    change_time(state, path, headers, TimeChange::Estimate(input.minutes)).await
}

#[derive(Deserialize)]
struct LogTime {
    minutes: i64,
    worked_on: Date,
    #[serde(default)]
    note: String,
}

async fn log_time(
    State(state): State<RepositoryState>,
    Path(path): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input: LogTime = read_json(request, MAX_BODY).await?;
    change_time(
        state,
        path,
        headers,
        TimeChange::Log {
            minutes: input.minutes,
            worked_on: input.worked_on,
            note: &input.note,
        },
    )
    .await
}

async fn remove_time(
    State(state): State<RepositoryState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    change_time(
        state,
        (owner, name, number),
        headers,
        TimeChange::Remove(id),
    )
    .await
}

async fn change_time(
    state: RepositoryState,
    (owner, name, number): (String, String, i64),
    headers: HeaderMap,
    change: TimeChange<'_>,
) -> Result<Response, Response> {
    let (repo, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    state
        .store
        .change_issue_time(&repo, &actor, credential, number, change)
        .await
        .map_err(|error| planning_error(error, unavailable))?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}
