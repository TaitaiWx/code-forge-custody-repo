use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_git::{ReadRepository, WikiChange, valid_wiki_page_name};
use forged_store::{AccountCredential, PipelineControlError, ReadableRepository, WikiWriteError};
use serde::Deserialize;
use tokio::time::timeout;

use super::{
    RepositoryState, authorize_read, identify, lock_write_policy, mutation_error, unavailable,
};
use crate::http::{api_error, private_response, read_json, write_auth};

const MAX_CONTENT: usize = 4 * 1024 * 1024;
const MAX_BODY: usize = MAX_CONTENT * 2 + 64 * 1024;
const MAX_MESSAGE: usize = 8192;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/wiki/pages", get(list))
        .route(
            "/api/repos/{owner}/{name}/wiki/pages/{page}",
            get(read).put(update).delete(remove),
        )
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let git = open_for_read(&state, &headers, &owner, &name).await?;
    let pages = match git.open_wiki(false).await.map_err(unavailable)? {
        Some(wiki) => timeout(Duration::from_secs(30), wiki.list())
            .await
            .map_err(|error| unavailable(error.into()))?
            .map_err(unavailable)?,
        None => Vec::new(),
    };
    Ok(private_response(Json(pages).into_response()))
}

async fn read(
    State(state): State<RepositoryState>,
    Path((owner, name, page)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let git = open_for_read(&state, &headers, &owner, &name).await?;
    let wiki = git
        .open_wiki(false)
        .await
        .map_err(unavailable)?
        .ok_or_else(page_missing)?;
    let content = wiki
        .read(&page)
        .await
        .map_err(unavailable)?
        .ok_or_else(page_missing)?;
    Ok(private_response(
        Json(serde_json::json!({ "name": page, "content": content })).into_response(),
    ))
}

async fn open_for_read(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<ReadRepository, Response> {
    let (repository, actor) = authorize_read(state, headers, owner, name).await?;
    let (current, git) = state
        .open_authorized(repository, Some(actor.id), false)
        .await?;
    require_wiki_available(state, &current).await?;
    if state
        .store
        .wiki_path_claimed(&current.namespace, &current.name)
        .await
        .map_err(unavailable)?
    {
        return Err(path_claimed());
    }
    Ok(git)
}

#[derive(Default, Deserialize)]
struct EditPage {
    content: Option<String>,
    message: Option<String>,
}

async fn update(
    State(state): State<RepositoryState>,
    Path((owner, name, page)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let input = read_json::<Option<EditPage>>(request, MAX_BODY)
        .await?
        .unwrap_or_default();
    let content = input.content.unwrap_or_default();
    let message = input.message.unwrap_or_default();
    if content.len() > MAX_CONTENT || message.len() > MAX_MESSAGE {
        return Err(api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "wiki page or edit message is too large",
        ));
    }
    if message.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid edit message"));
    }
    let Some(sha) = change_page(
        state,
        (owner, name, page),
        (actor, credential, headers),
        Some((content, message)),
    )
    .await?
    else {
        return Err(page_missing());
    };
    Ok(private_response(
        Json(serde_json::json!({ "sha": sha })).into_response(),
    ))
}

async fn remove(
    State(state): State<RepositoryState>,
    Path(path): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    change_page(state, path, (actor, credential, headers), None).await?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn change_page(
    state: RepositoryState,
    (owner, name, page): (String, String, String),
    (actor, credential, headers): (forged_store::Identity, write_auth::Credential, HeaderMap),
    update: Option<(String, String)>,
) -> Result<Option<String>, Response> {
    if !valid_wiki_page_name(&page) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid page name"));
    }
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if !repository.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let tracker = state
        .uploads
        .clone()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "wiki writes unavailable"))?;
    // A disconnected request must not cancel the Git reference publication.
    tracker
        .spawn(async move {
            let _queue = lock_write_policy(&state, repository.id).await?;
            let (current, git) = state
                .open_authorized(repository, Some(actor.id), false)
                .await?;
            require_wiki_available(&state, &current).await?;
            let identity = match credential {
                write_auth::Credential::Pat => {
                    write_auth::bearer_token(&headers).map(AccountCredential::PersonalToken)
                }
                write_auth::Credential::Session => {
                    write_auth::session_token(&headers).map(AccountCredential::BrowserSession)
                }
            }
            .ok_or_else(credential_changed)?;
            let reserved = state
                .store
                .reserve_wiki_write(&current, &actor, identity)
                .await
                .map_err(write_error)?;
            let wiki = git.open_wiki(update.is_some()).await.map_err(unavailable)?;
            let sha = if let Some(wiki) = wiki {
                let change = match &update {
                    Some((content, message)) => WikiChange::Update { content, message },
                    None => WikiChange::Delete,
                };
                wiki.change(&page, &actor.username, &actor.email, change)
                    .await
                    .map_err(unavailable)?
            } else {
                None
            };
            let activity = update
                .as_ref()
                .and(sha.as_deref())
                .map(|sha| (page.as_str(), sha));
            if let Err(error) = reserved.finish(current.id, actor.id, activity).await {
                // A published ref can already be observed. Reporting failure here
                // would encourage a client retry to create a duplicate commit.
                eprintln!(
                    "wiki activity for repository {} failed: {error:#}",
                    current.id
                );
            }
            Ok(sha)
        })
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn require_wiki_available(
    state: &RepositoryState,
    repository: &ReadableRepository,
) -> Result<(), Response> {
    if !repository.wiki_enabled {
        return Err(wiki_disabled());
    }
    let root = state.repositories().to_owned();
    let id = repository.id;
    let pending =
        tokio::task::spawn_blocking(move || forged_git::repository_transfer_pending(&root, id))
            .await
            .map_err(|error| unavailable(error.into()))?
            .map_err(unavailable)?;
    if pending {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository transfer requires recovery",
        ));
    }
    Ok(())
}

fn write_error(error: WikiWriteError) -> Response {
    match error {
        WikiWriteError::Disabled => wiki_disabled(),
        WikiWriteError::PathClaimed => path_claimed(),
        WikiWriteError::CredentialChanged => credential_changed(),
        WikiWriteError::Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "write access required")
        }
        WikiWriteError::Repository(error) => mutation_error(error),
    }
}

fn page_missing() -> Response {
    api_error(StatusCode::NOT_FOUND, "page not found")
}

fn wiki_disabled() -> Response {
    api_error(StatusCode::NOT_FOUND, "wiki is disabled")
}

fn credential_changed() -> Response {
    api_error(
        StatusCode::UNAUTHORIZED,
        "authorization changed; retry the request",
    )
}

fn path_claimed() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "wiki path belongs to another repository",
    )
}
