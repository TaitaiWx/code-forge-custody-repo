use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, put},
};
use chrono::{DateTime, Utc};
use forged_store::{
    AccountCredential, Identity, IssueMetadataError, LabelTarget, PipelineControlError,
    ReadableRepository,
};
use serde::Deserialize;
use serde_json::json;

use crate::http::{
    api_error, private_response, read_json, repository::RepositoryState, write_auth,
};

const LABELS: &str = "/api/repos/{owner}/{name}/labels";
const MILESTONES: &str = "/api/repos/{owner}/{name}/milestones";
const BODY_LIMIT: usize = 25 << 20;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut labels = get(list_labels);
    let mut milestones = get(list_milestones);
    let mut router = Router::new();
    if writes {
        labels = labels.post(create_label);
        milestones = milestones.post(create_milestone);
        router = router
            .route(
                "/api/repos/{owner}/{name}/labels/{id}",
                delete(delete_label),
            )
            .route(
                "/api/repos/{owner}/{name}/issues/{number}/labels",
                put(set_issue_labels),
            )
            .route(
                "/api/repos/{owner}/{name}/prs/{number}/labels",
                put(set_pr_labels),
            );
    }
    router.route(LABELS, labels).route(MILESTONES, milestones)
}

async fn list_labels(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let labels = state
        .store
        .repository_labels(repo.id, actor.map(|user| user.id))
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(labels).into_response()))
}

#[derive(Default, Deserialize)]
struct CreateLabel {
    name: Option<String>,
    color: Option<String>,
    description: Option<String>,
}

async fn create_label(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        authorize_mutation(&state, &headers, &owner, &name, "forbidden").await?;
    let input = read_json::<Option<CreateLabel>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let id = state
        .store
        .create_repository_label(
            &repo,
            &actor,
            credential,
            input.name.as_deref().unwrap_or_default(),
            input.color.as_deref().unwrap_or_default(),
            input.description.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(mutation_error)?;
    Ok(created(id))
}

async fn delete_label(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        authorize_mutation(&state, &headers, &owner, &name, "forbidden").await?;
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    state
        .store
        .delete_repository_label(&repo, &actor, credential, id)
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

#[derive(Default, Deserialize)]
struct SetLabels {
    label_ids: Option<Vec<i64>>,
}

async fn set_issue_labels(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    set_labels(&state, &owner, &name, &number, LabelTarget::Issue, request).await
}

async fn set_pr_labels(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    set_labels(
        &state,
        &owner,
        &name,
        &number,
        LabelTarget::PullRequest,
        request,
    )
    .await
}

async fn set_labels(
    state: &RepositoryState,
    owner: &str,
    name: &str,
    number: &str,
    target: fn(i64) -> LabelTarget,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        authorize_mutation(state, &headers, owner, name, "write access required").await?;
    let number = number
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid number"))?;
    let input = read_json::<Option<SetLabels>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    state
        .store
        .replace_repository_labels(
            &repo,
            &actor,
            credential,
            target(number),
            input.label_ids.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

#[derive(Deserialize)]
struct MilestoneQuery {
    state: Option<String>,
}

async fn list_milestones(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<MilestoneQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let milestones = state
        .store
        .repository_milestones(
            repo.id,
            actor.map(|user| user.id),
            query.state.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(milestones).into_response()))
}

#[derive(Default, Deserialize)]
struct CreateMilestone {
    title: Option<String>,
    description: Option<String>,
    due_at: Option<String>,
}

async fn create_milestone(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        authorize_mutation(&state, &headers, &owner, &name, "forbidden").await?;
    let input = read_json::<Option<CreateMilestone>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let due_at = input
        .due_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|time| time.with_timezone(&Utc));
    let id = state
        .store
        .create_repository_milestone(
            &repo,
            &actor,
            credential,
            input.title.as_deref().unwrap_or_default(),
            input.description.as_deref().unwrap_or_default(),
            due_at,
        )
        .await
        .map_err(mutation_error)?;
    Ok(created(id))
}

async fn authorize_mutation<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
    owner: &str,
    name: &str,
    denied: &'static str,
) -> Result<(ReadableRepository, Identity, AccountCredential<'a>), Response> {
    let unauthorized = || api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    let (actor, credential) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let repo = state.lookup(owner, name, Some(actor.id), false).await?;
    if !repo.can_write && !repo.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, denied));
    }
    let account = credential.account(headers).ok_or_else(unauthorized)?;
    Ok((repo, actor, account))
}

fn created(id: i64) -> Response {
    private_response((StatusCode::CREATED, Json(json!({ "id": id }))).into_response())
}

fn mutation_error(error: IssueMetadataError) -> Response {
    use IssueMetadataError::*;
    let (status, message) = match error {
        Repository(PipelineControlError::RepositoryNotFound) => {
            (StatusCode::NOT_FOUND, "repo not found")
        }
        Repository(PipelineControlError::RepositoryChanged) => {
            (StatusCode::CONFLICT, "repository changed; reload and retry")
        }
        Repository(PipelineControlError::Forbidden) => {
            (StatusCode::FORBIDDEN, "write access required")
        }
        Repository(PipelineControlError::Maintenance(_)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        Repository(PipelineControlError::Unavailable(error)) => return unavailable(error),
        Repository(error) => return unavailable(anyhow::anyhow!("{error:?}")),
        CredentialChanged => (StatusCode::UNAUTHORIZED, "unauthorized"),
        NameRequired => (StatusCode::BAD_REQUEST, "name required"),
        LabelExists => (StatusCode::BAD_REQUEST, "label already exists"),
        LabelNotFound => (StatusCode::NOT_FOUND, "not found"),
        LabelOutsideRepository => (StatusCode::BAD_REQUEST, "invalid label id"),
        TargetNotFound(LabelTarget::Issue(_)) => (StatusCode::NOT_FOUND, "issue not found"),
        TargetNotFound(LabelTarget::PullRequest(_)) => (StatusCode::NOT_FOUND, "PR not found"),
        TitleRequired => (StatusCode::BAD_REQUEST, "title required"),
        MilestoneExists => (StatusCode::BAD_REQUEST, "milestone already exists"),
    };
    api_error(status, message)
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("issue metadata unavailable: {error:#}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "issue metadata unavailable",
    )
}
