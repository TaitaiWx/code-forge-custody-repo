use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{Contributor, ReadableRepository, RepositoryLicense};
use serde::{Deserialize, Serialize};

use crate::{
    repository_index::{self, MetadataKind},
    repository_stats::{self, GitStats},
};

use super::{RepositoryState, api_error, private_response, write_auth};

#[derive(Serialize)]
struct Insights {
    default_branch: String,
    total_contributors: i64,
    top_contributors: Vec<Contributor>,
    #[serde(flatten)]
    git: GitStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    license: Option<RepositoryLicense>,
}

#[derive(Deserialize)]
struct ContributorQuery {
    limit: Option<i64>,
}

#[derive(Deserialize, Default)]
struct InsightsQuery {
    week_start: Option<jiff::civil::Date>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    head: String,
}

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut router = Router::new()
        .route("/api/repos/{owner}/{name}/insights", get(insights))
        .route("/api/repos/{owner}/{name}/languages", get(languages))
        .route("/api/repos/{owner}/{name}/contributors", get(contributors))
        .route("/api/repos/{owner}/{name}/license", get(license));
    if writes {
        router = router
            .route(
                "/api/repos/{owner}/{name}/contributors/refresh",
                post(refresh_contributors),
            )
            .route(
                "/api/repos/{owner}/{name}/license/refresh",
                post(refresh_license),
            );
    }
    router
}

async fn languages(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, git) = state.open_browse(&headers, &owner, &name).await?;
    let totals = repository_stats::language_totals(&git, &repo.default_branch)
        .await
        .unwrap_or_default();
    current_access(&state, &headers, &repo).await?;
    Ok(private_response(Json(totals).into_response()))
}

async fn insights(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<InsightsQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    if let Some(week) = query.week_start {
        let result = repository_stats::week_commits(
            &git,
            &repo.default_branch,
            &query.head,
            week,
            query.offset,
        )
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "refresh repository insights"))?;
        if current_access(&state, &headers, &repo).await? != Some(actor.id) {
            return Err(api_error(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
        return Ok(private_response(Json(result).into_response()));
    }
    let (git_stats, contributors, license) = tokio::try_join!(
        repository_stats::insights(&git, &repo.default_branch),
        state.store.indexed_contributors(repo.id, actor.id, 10),
        state.store.indexed_license(repo.id, actor.id),
    )
    .map_err(unavailable)?;
    if current_access(&state, &headers, &repo).await? != Some(actor.id) {
        return Err(api_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    Ok(private_response(
        Json(Insights {
            default_branch: repo.default_branch,
            total_contributors: contributors.0,
            top_contributors: contributors.1,
            git: git_stats,
            license: license.filter(|license| !license.spdx.is_empty()),
        })
        .into_response(),
    ))
}

async fn contributors(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ContributorQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.map_or(0, |actor| actor.id);
    let limit = query
        .limit
        .filter(|limit| (1..=500).contains(limit))
        .unwrap_or(100);
    let (_, contributors) = state
        .store
        .indexed_contributors(repo.id, actor, limit)
        .await
        .map_err(unavailable)?;
    current_access(&state, &headers, &repo).await?;
    Ok(private_response(Json(contributors).into_response()))
}

async fn license(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.map_or(0, |actor| actor.id);
    let license = state
        .store
        .indexed_license(repo.id, actor)
        .await
        .map_err(unavailable)?;
    current_access(&state, &headers, &repo).await?;
    Ok(private_response(
        Json(license.unwrap_or_default()).into_response(),
    ))
}

async fn refresh_contributors(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) =
        refresh(&state, &headers, &owner, &name, MetadataKind::Contributors).await?;
    let (_, contributors) = state
        .store
        .indexed_contributors(repo.id, actor, 200)
        .await
        .map_err(unavailable)?;
    current_access(&state, &headers, &repo).await?;
    Ok(private_response(Json(contributors).into_response()))
}

async fn refresh_license(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = refresh(&state, &headers, &owner, &name, MetadataKind::License).await?;
    let license = state
        .store
        .indexed_license(repo.id, actor)
        .await
        .map_err(unavailable)?;
    current_access(&state, &headers, &repo).await?;
    Ok(private_response(
        Json(license.unwrap_or_default()).into_response(),
    ))
}

async fn refresh(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    kind: MetadataKind,
) -> Result<(ReadableRepository, i64), Response> {
    let (repo, actor, credential) =
        write_auth::authorize_repository_read_mutation(state, headers, owner, name).await?;
    if !repo.can_write {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository write access required",
        ));
    }
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    repository_index::refresh_metadata(&state.store, &repo, &actor, credential, &git, kind)
        .await
        .map_err(|error| {
            write_auth::repository_discussion_error(
                error,
                "repo not found",
                "repository index unavailable",
            )
        })?;
    Ok((repo, actor.id))
}

async fn current_access(
    state: &RepositoryState,
    headers: &HeaderMap,
    expected: &ReadableRepository,
) -> Result<Option<i64>, Response> {
    let (repo, actor) = state
        .authorize(headers, &expected.namespace, &expected.name, false)
        .await?;
    if repo.id != expected.id || repo.default_branch != expected.default_branch {
        return Err(api_error(StatusCode::CONFLICT, "repository changed"));
    }
    Ok(actor.map(|actor| actor.id))
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository insights unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "repository insights unavailable",
    )
}
