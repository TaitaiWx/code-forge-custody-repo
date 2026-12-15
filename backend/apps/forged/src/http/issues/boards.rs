use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use forged_store::{
    AccountCredential, Identity, IssueBoardCardPlacement, IssueBoardError, NewIssueBoardColumn,
    PipelineControlError, ReadableRepository,
};
use serde::{Deserialize, de::DeserializeOwned};

use super::super::{
    api_error, private_response, read_json, repository::RepositoryState, write_auth,
};

const LIST: &str = "/api/repos/{owner}/{name}/boards";
const DETAIL: &str = "/api/repos/{owner}/{name}/boards/{board_id}";
const MAX_BODY: usize = 25 << 20;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut collection = get(list);
    let mut item = get(detail);
    let mut routes = Router::new();
    if writes {
        collection = collection.post(create);
        item = item.delete(remove);
        routes = routes
            .route(
                "/api/repos/{owner}/{name}/boards/{board_id}/columns",
                post(add_column),
            )
            .route(
                "/api/repos/{owner}/{name}/boards/{board_id}/columns/{col_id}",
                delete(remove_column),
            )
            .route(
                "/api/repos/{owner}/{name}/boards/{board_id}/cards",
                post(place_card),
            )
            .route(
                "/api/repos/{owner}/{name}/boards/{board_id}/cards/{issue_id}",
                delete(remove_card),
            );
    }
    routes.route(LIST, collection).route(DETAIL, item)
}

#[derive(Default, Deserialize)]
struct CreateBoard {
    name: Option<String>,
    description: Option<String>,
    seed_default: Option<bool>,
}

#[derive(Default, Deserialize)]
struct AddColumn {
    title: Option<String>,
    label_id: Option<i64>,
    state: Option<String>,
    position: Option<i64>,
}

#[derive(Default, Deserialize)]
struct PlaceCard {
    column_id: Option<i64>,
    issue_id: Option<i64>,
    position: Option<f64>,
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let boards = state
        .store
        .list_issue_boards(repository.id, actor.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(boards).into_response()))
}

async fn detail(
    State(state): State<RepositoryState>,
    Path((owner, name, board_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let board_id = positive_id(&board_id, "invalid board_id")?;
    let board = state
        .store
        .issue_board(repository.id, actor.id, board_id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "board not found"))?;
    Ok(private_response(Json(board).into_response()))
}

async fn create(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repository, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let input: CreateBoard = body(request).await?;
    let board = state
        .store
        .create_issue_board(
            &repository,
            &actor,
            credential,
            input.name.as_deref().unwrap_or_default(),
            input.description.as_deref().unwrap_or_default(),
            input.seed_default.unwrap_or_default(),
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(board)).into_response(),
    ))
}

async fn remove(
    State(state): State<RepositoryState>,
    Path((owner, name, board_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let board_id = positive_id(&board_id, "invalid board_id")?;
    state
        .store
        .delete_issue_board(&repository, &actor, credential, board_id)
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn add_column(
    State(state): State<RepositoryState>,
    Path((owner, name, board_id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repository, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let board_id = positive_id(&board_id, "invalid board_id")?;
    let input: AddColumn = body(request).await?;
    let column = state
        .store
        .add_issue_board_column(
            &repository,
            &actor,
            credential,
            board_id,
            NewIssueBoardColumn {
                title: input.title.as_deref().unwrap_or_default(),
                label_id: input.label_id,
                state: input.state.as_deref().unwrap_or_default(),
                position: input.position.unwrap_or_default(),
            },
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(column)).into_response(),
    ))
}

async fn remove_column(
    State(state): State<RepositoryState>,
    Path((owner, name, board_id, col_id)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let board_id = positive_id(&board_id, "invalid board_id")?;
    let column_id = positive_id(&col_id, "invalid col_id")?;
    state
        .store
        .delete_issue_board_column(&repository, &actor, credential, board_id, column_id)
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn place_card(
    State(state): State<RepositoryState>,
    Path((owner, name, board_id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repository, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let board_id = positive_id(&board_id, "invalid board_id")?;
    let input: PlaceCard = body(request).await?;
    state
        .store
        .place_issue_board_card(
            &repository,
            &actor,
            credential,
            board_id,
            IssueBoardCardPlacement {
                column_id: input.column_id.unwrap_or_default(),
                issue_id: input.issue_id.unwrap_or_default(),
                position: input.position.unwrap_or_default(),
            },
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn remove_card(
    State(state): State<RepositoryState>,
    Path((owner, name, board_id, issue_id)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let board_id = positive_id(&board_id, "invalid board_id")?;
    let issue_id = positive_id(&issue_id, "invalid issue_id")?;
    state
        .store
        .remove_issue_board_card(&repository, &actor, credential, board_id, issue_id)
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

pub(super) async fn identify(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))
}

pub(super) async fn authorize_write<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity, AccountCredential<'a>), Response> {
    let (actor, credential) = identify(state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let repository = state.lookup(owner, name, Some(actor.id), false).await?;
    if !repository.can_write && !repository.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    let credential = credential
        .account(headers)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    Ok((repository, actor, credential))
}

async fn body<T: Default + DeserializeOwned>(request: Request) -> Result<T, Response> {
    Ok(read_json::<Option<T>>(request, MAX_BODY)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?
        .unwrap_or_default())
}

fn positive_id(value: &str, message: &'static str) -> Result<i64, Response> {
    value
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, message))
}

fn mutation_error(error: IssueBoardError) -> Response {
    planning_error(error, unavailable)
}

pub(super) fn planning_error(
    error: IssueBoardError,
    unavailable: fn(anyhow::Error) -> Response,
) -> Response {
    match error {
        IssueBoardError::CredentialChanged => api_error(StatusCode::UNAUTHORIZED, "unauthorized"),
        IssueBoardError::Invalid(message) => api_error(StatusCode::BAD_REQUEST, message),
        IssueBoardError::NotFound(message) => api_error(StatusCode::NOT_FOUND, message),
        IssueBoardError::Unavailable(error) => unavailable(error),
        IssueBoardError::Repository(error) => match error {
            PipelineControlError::RepositoryNotFound => {
                api_error(StatusCode::NOT_FOUND, "repo not found")
            }
            PipelineControlError::RepositoryChanged => {
                api_error(StatusCode::CONFLICT, "repository changed; reload and retry")
            }
            PipelineControlError::Forbidden => api_error(StatusCode::FORBIDDEN, "forbidden"),
            PipelineControlError::Maintenance(_) => api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Forge is in maintenance mode",
            ),
            PipelineControlError::Unavailable(error) => unavailable(error),
            error => unavailable(anyhow::anyhow!("{error:?}")),
        },
    }
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("issue board unavailable: {error:#}");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "issue board unavailable")
}
