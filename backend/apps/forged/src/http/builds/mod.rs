mod verify;
use super::{
    api_error, private_response, read_json, releases::mutation_identity,
    repository::RepositoryState,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{
    ArtifactFilter, BuildArtifact, ReleaseNotes, ReleaseRequest, RepoRead, VerifiedBuild,
};
use serde::Deserialize;
use std::{collections::HashSet, time::Duration};

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let router = Router::new().route("/api/repos/{owner}/{name}/artifacts", get(list));
    if writes {
        router
            .route(
                "/api/repos/{owner}/{name}/artifacts/{id}/verify",
                post(check),
            )
            .route(
                "/api/repos/{owner}/{name}/release-rule",
                get(rule).put(save_rule),
            )
    } else {
        router
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Filters {
    before: i64,
    branch: String,
    tag: String,
    commit: String,
    platform: String,
    arch: String,
    successful: bool,
}

fn unavailable(err: anyhow::Error) -> Response {
    eprintln!("artifact catalog: {err:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "artifact catalog unavailable",
    )
}

pub(super) async fn tag_commit(
    git: &forged_git::ReadRepository,
    tag: &str,
) -> Result<String, Response> {
    if !forged_git::valid_tag_name(tag) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid Git tag"));
    }
    git.resolve_commit(&format!("refs/tags/{tag}"))
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Git tag does not exist"))
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(q): Query<Filters>,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "login required"))?;
    if q.before < 0
        || q.branch.len() > 255
        || q.commit.len() > 64
        || !q.commit.bytes().all(|b| b.is_ascii_hexdigit())
        || [&q.platform, &q.arch]
            .iter()
            .any(|s| s.len() > 32 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid artifact filter",
        ));
    }
    let id = repo.id;
    let mut commit = q.commit.to_ascii_lowercase();
    if !q.tag.is_empty() {
        let (_, git) = state.open_authorized(repo, Some(actor.id), false).await?;
        let sha = tag_commit(&git, &q.tag).await?;
        if !sha.starts_with(&commit) {
            return Ok(private_response(
                Json(Vec::<BuildArtifact>::new()).into_response(),
            ));
        }
        commit = sha;
    }
    let rows = state
        .store
        .builds(
            id,
            &ArtifactFilter {
                before: q.before,
                branch: q.branch,
                commit,
                platform: q.platform.to_ascii_lowercase(),
                arch: q.arch.to_ascii_lowercase(),
                successful: q.successful,
                ..Default::default()
            },
        )
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(rows).into_response()))
}

async fn run_check(
    state: &RepositoryState,
    repo: i64,
    actor: i64,
    build: BuildArtifact,
) -> Result<BuildArtifact> {
    let id = build.id;
    let previous = build.verified_at.clone();
    let result = tokio::time::timeout(
        Duration::from_secs(120),
        verify::check(state, repo, actor, build),
    )
    .await?;
    if result.is_err() && !previous.is_empty() {
        state.store.invalidate_artifact_check(id, &previous).await?;
    }
    result
}
fn invalid(err: anyhow::Error) -> Response {
    eprintln!("artifact verification: {err:#}");
    api_error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "check repository signing key, signature, commit and checksums",
    )
}

async fn check(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = mutation_identity(&state, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if !repo.can_write || repo.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let build = find(&state, repo.id, id).await?;
    let checked = run_check(&state, repo.id, actor.id, build)
        .await
        .map_err(invalid)?;
    Ok(private_response(Json(checked).into_response()))
}

async fn find(state: &RepositoryState, repo: i64, id: i64) -> Result<BuildArtifact, Response> {
    if id > 0
        && let Some(b) = state
            .store
            .builds(
                repo,
                &ArtifactFilter {
                    id,
                    successful: true,
                    ..Default::default()
                },
            )
            .await
            .map_err(unavailable)?
            .pop()
    {
        return Ok(b);
    }
    Err(api_error(
        StatusCode::NOT_FOUND,
        "successful artifact not found",
    ))
}

async fn verify_build(
    state: &RepositoryState,
    repo: i64,
    actor: i64,
    build: BuildArtifact,
) -> Result<VerifiedBuild> {
    let signature = build.signature_id.context("signature required")?;
    let artifact = run_check(state, repo, actor, build).await?;
    Ok(VerifiedBuild {
        artifact,
        signature,
    })
}
pub(super) async fn verified(
    state: &RepositoryState,
    repo: i64,
    actor: i64,
    id: i64,
    sha: &str,
) -> Result<VerifiedBuild, Response> {
    let build = find(state, repo, id).await?;
    if build.commit_sha != sha {
        return Err(api_error(
            StatusCode::CONFLICT,
            "artifact does not match commit",
        ));
    }
    verify_build(state, repo, actor, build)
        .await
        .map_err(invalid)
}

async fn rule(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, _) = state.authorize(&headers, &owner, &name, false).await?;
    if !repo.can_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "admin only"));
    }
    let rule = state
        .store
        .release_rule(repo.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(
        Json(
            rule.split(',')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
        )
        .into_response(),
    ))
}

async fn save_rule(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (actor, _) = mutation_identity(&state, request.headers()).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if !repo.can_admin || repo.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "admin only"));
    }
    let names: Vec<String> = read_json(request, 4096).await?;
    if names.len() > 16
        || names.iter().collect::<HashSet<_>>().len() != names.len()
        || names.iter().any(|s| {
            s.is_empty()
                || s.len() > 100
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid or duplicate artifact name",
        ));
    }
    state
        .store
        .set_release_rule(&repo, &actor, &names.join(","))
        .await
        .map_err(|_| api_error(StatusCode::CONFLICT, "cannot change release rule"))?;
    Ok(private_response(Json(names).into_response()))
}

async fn publish(state: &RepositoryState, req: ReleaseRequest) -> Result<()> {
    let Some(actor) = state.store.release_actor(req.actor_id).await? else {
        return Ok(());
    };
    let Some(repo) = state.store.repository_by_id(req.repo_id).await? else {
        return Ok(());
    };
    let RepoRead::Allowed(repo) = state
        .store
        .read_repository(&repo.namespace, &repo.name, Some(actor.id))
        .await?
    else {
        return Ok(());
    };
    if repo.id != req.repo_id || !repo.can_write || repo.is_archived {
        return Ok(());
    }
    let mut selected = Vec::new();
    for name in req.names.split(',') {
        let Some(build) = state
            .store
            .builds(
                repo.id,
                &ArtifactFilter {
                    name: name.to_string(),
                    commit: req.commit_sha.clone(),
                    branch: "main".to_string(),
                    successful: true,
                    ..Default::default()
                },
            )
            .await?
            .into_iter()
            .next()
        else {
            return Ok(());
        };
        if build.signature_id.is_none() {
            return Ok(());
        }
        selected.push(build)
    }
    let mut builds = Vec::new();
    for build in selected {
        builds.push(verify_build(state, repo.id, actor.id, build).await?);
    }
    let Some((_, git)) =
        crate::repository_storage::open_repository(&state.store, state.repositories(), repo.id)
            .await?
    else {
        return Ok(());
    };
    ensure!(
        git.resolve_commit(&format!("refs/tags/{}", req.tag))
            .await?
            .as_deref()
            == Some(&req.commit_sha),
        "tag moved"
    );
    let version =
        semver::Version::parse(req.tag.strip_prefix('v').context("version tag required")?)?;
    let notes = ReleaseNotes {
        name: &req.tag,
        body: "",
        is_draft: false,
        is_prerelease: version.major == 0 || !version.pre.is_empty(),
    };
    state
        .store
        .publish_tag(&repo, &actor, &req, notes, &builds)
        .await
        .map_err(|e| anyhow::anyhow!("automatic release: {e:?}"))?;
    Ok(())
}

pub(crate) async fn run_tag_releases(
    state: RepositoryState,
    stop: tokio_util::sync::CancellationToken,
) {
    loop {
        tokio::select! {
        _=stop.cancelled()=>return,
        _=tokio::time::sleep(Duration::from_secs(10))=>{}
        }
        match state.store.due_tag_release().await {
            Ok(Some(req)) => tokio::select! {
            _=stop.cancelled()=>return,
            result=publish(&state,req)=>if let Err(err)=result{eprintln!("tag release: {err:#}")}
            },
            Ok(None) => {}
            Err(err) => eprintln!("tag release queue: {err:#}"),
        }
    }
}
