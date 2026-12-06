use axum::{
    Json, Router,
    extract::{Path, Request, State},
    handler::Handler,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get},
};
use forged_store::{
    AccountCredential, Identity, PullRequestError, ReactionError, ReactionTarget, ReactionUpdate,
    ReadableRepository,
};
use serde::Deserialize;

use crate::http::{
    api_error, private_response, read_json, repository::RepositoryState, write_auth,
};

const MAX_BODY: usize = 25 << 20;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    use ReactionTarget::*;
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/reactions",
            body(writes, |repo, number| PullRequestBody(repo, number)),
        )
        .route(
            "/api/repos/{owner}/{name}/issues/{number}/reactions",
            body(writes, |repo, number| IssueBody(repo, number)),
        )
        .route(
            "/api/comments/pr/{id}/reactions",
            comment(writes, PullRequestComment),
        )
        .route(
            "/api/comments/issue/{id}/reactions",
            comment(writes, IssueComment),
        )
        .route(
            "/api/comments/review/{id}/reactions",
            comment(writes, ReviewComment),
        )
}

fn body(
    writes: bool,
    target: fn(&ReadableRepository, i64) -> ReactionTarget<'_>,
) -> MethodRouter<RepositoryState> {
    let handle = move |State(state): State<RepositoryState>,
                       Path((owner, name, number)): Path<(String, String, String)>,
                       request: Request| async move {
        let headers = request.headers().clone();
        let (actor, credential) = authenticate(&state, &headers, request.method()).await?;
        let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
        let number = number
            .parse()
            .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid number"))?;
        react(&state, request, target(&repo, number), &actor, credential).await
    };
    methods(writes, handle)
}

fn comment(
    writes: bool,
    target: fn(i64) -> ReactionTarget<'static>,
) -> MethodRouter<RepositoryState> {
    let handle = move |State(state): State<RepositoryState>,
                       Path(id): Path<String>,
                       request: Request| async move {
        let headers = request.headers().clone();
        let (actor, credential) = authenticate(&state, &headers, request.method()).await?;
        let id = id
            .parse()
            .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
        react(&state, request, target(id), &actor, credential).await
    };
    methods(writes, handle)
}

fn methods<H, T>(writes: bool, handle: H) -> MethodRouter<RepositoryState>
where
    H: Handler<T, RepositoryState>,
    T: 'static,
{
    let allow = if writes { "GET, POST, DELETE" } else { "GET" };
    let unsupported = move || async move {
        let mut response = api_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allow));
        response
    };
    let route = get(handle.clone()).head(unsupported).fallback(unsupported);
    if writes {
        route.post(handle.clone()).delete(handle)
    } else {
        route
    }
}

async fn authenticate<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
    method: &Method,
) -> Result<(Identity, AccountCredential<'a>), Response> {
    let (actor, credential) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    if method != Method::GET {
        write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    }
    let credential = credential.account(headers).ok_or_else(unauthorized)?;
    Ok((actor, credential))
}

#[derive(Deserialize)]
struct AddReaction {
    emoji: Option<String>,
}

async fn react(
    state: &RepositoryState,
    request: Request,
    target: ReactionTarget<'_>,
    actor: &Identity,
    credential: AccountCredential<'_>,
) -> Result<Response, Response> {
    let rows = match *request.method() {
        Method::GET => state.store.list_reactions(target, actor, credential).await,
        Method::POST => {
            let input = read_json::<Option<AddReaction>>(request, MAX_BODY).await?;
            let emoji = input.and_then(|input| input.emoji).unwrap_or_default();
            state
                .store
                .update_reaction(target, actor, credential, ReactionUpdate::Add(emoji))
                .await
        }
        Method::DELETE => {
            let emoji = url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
                .find(|(key, _)| key == "emoji")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            state
                .store
                .update_reaction(target, actor, credential, ReactionUpdate::Remove(emoji))
                .await
        }
        _ => {
            return Err(api_error(
                StatusCode::METHOD_NOT_ALLOWED,
                "method not allowed",
            ));
        }
    }
    .map_err(|error| reaction_error(target, error))?;
    Ok(private_response(Json(rows).into_response()))
}

fn reaction_error(target: ReactionTarget<'_>, error: ReactionError) -> Response {
    let (message, comment) = match target {
        ReactionTarget::PullRequestBody(..) => ("PR not found", false),
        ReactionTarget::IssueBody(..) => ("issue not found", false),
        _ => ("comment not found", true),
    };
    match error {
        ReactionError::NotFound | ReactionError::Repository(PullRequestError::NotFound) => {
            api_error(StatusCode::NOT_FOUND, message)
        }
        ReactionError::UnsupportedEmoji(emoji) => private_response(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("unsupported reaction {emoji:?}")})),
            )
                .into_response(),
        ),
        ReactionError::Repository(PullRequestError::Forbidden) if comment => {
            api_error(StatusCode::NOT_FOUND, message)
        }
        ReactionError::Repository(PullRequestError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "forbidden")
        }
        ReactionError::Repository(PullRequestError::Unauthorized) => unauthorized(),
        ReactionError::Repository(PullRequestError::Changed) => {
            api_error(StatusCode::CONFLICT, "repository changed; reload and retry")
        }
        ReactionError::Repository(PullRequestError::Maintenance(message)) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": message})),
            )
                .into_response(),
        ),
        error => {
            eprintln!("reactions unavailable: {error:?}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "reactions unavailable")
        }
    }
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}
