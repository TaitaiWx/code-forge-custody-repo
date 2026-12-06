use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{CiRequestContext, PullRequestError};
use serde::Deserialize;

use super::{api_error, private_response, read_json, repository::RepositoryState, write_auth};

const BODY_LIMIT: usize = 25 << 20;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut repository = get(list);
    if writes {
        repository = repository.put(replace);
    }
    Router::new()
        .route("/api/repos/{owner}/{name}/topics", repository)
        .route("/api/topics/popular", get(popular))
        .route("/api/topics/{topic}", get(repositories_by_topic))
}

pub(super) fn discovery_router() -> Router<RepositoryState> {
    Router::new().route("/api/discover", get(discover))
}

async fn discover(State(state): State<RepositoryState>, uri: Uri) -> Result<Response, Response> {
    let by_stars = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == "sort")
        .is_some_and(|(_, value)| value == "stars");
    let results = state
        .store
        .discover_public_repositories(by_stars, requested_limit(&uri))
        .await
        .map_err(|error| {
            eprintln!("repository discovery unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "repository discovery unavailable",
            )
        })?;
    Ok(private_response(Json(results).into_response()))
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let topics = state
        .store
        .repository_topics(repo.id, actor.map(|user| user.id))
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "repo not found"))?;
    Ok(private_response(
        Json(serde_json::json!({"topics": topics})).into_response(),
    ))
}

#[derive(Default, Deserialize)]
struct ReplaceTopics {
    topics: Option<Vec<Option<String>>>,
}

async fn replace(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        write_auth::authorize_repository_read_mutation(&state, &headers, &owner, &name).await?;
    if !repo.can_write && !repo.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    let ip = write_auth::BrowserTransport::peer(&request)
        .map(|address| address.to_string())
        .unwrap_or_default();
    let audit = CiRequestContext {
        actor: &actor,
        ip: &ip,
        user_agent: headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    };
    let input = read_json::<Option<ReplaceTopics>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let topics = state
        .store
        .set_repository_topics(
            &repo,
            &audit,
            credential,
            input.topics.iter().flatten().filter_map(Option::as_deref),
        )
        .await
        .map_err(mutation_error)?;
    Ok(private_response(
        Json(serde_json::json!({"topics": topics})).into_response(),
    ))
}

async fn popular(State(state): State<RepositoryState>, uri: Uri) -> Result<Response, Response> {
    let topics = state
        .store
        .popular_repository_topics(requested_limit(&uri))
        .await
        .map_err(unavailable)?;
    Ok(Json(topics).into_response())
}

async fn repositories_by_topic(
    State(state): State<RepositoryState>,
    Path(topic): Path<String>,
    uri: Uri,
) -> Result<Response, Response> {
    let repositories = state
        .store
        .public_repositories_by_topic(&topic, requested_limit(&uri))
        .await
        .map_err(unavailable)?;
    Ok(Json(repositories).into_response())
}

fn requested_limit(uri: &Uri) -> i64 {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find_map(|(key, value)| (key == "limit").then_some(value))
        .and_then(|value| value.parse().ok())
        .unwrap_or_default()
}

fn mutation_error(error: PullRequestError) -> Response {
    match error {
        PullRequestError::Unavailable(error) => unavailable(error),
        error => write_auth::repository_discussion_error(
            error,
            "repo not found",
            "repository topics unavailable",
        ),
    }
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository topics unavailable: {error:#}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "repository topics unavailable",
    )
}
