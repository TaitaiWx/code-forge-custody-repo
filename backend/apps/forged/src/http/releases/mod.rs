mod assets;

pub(crate) use assets::recover_release_assets;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{
    AccountCredential, Identity, PipelineControlError, ReadableRepository, Release, ReleaseAsset,
    ReleaseMutationError, ReleaseNotes,
};
use jiff::Timestamp;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};

use super::{api_error, private_response, read_json, repository::RepositoryState, write_auth};

const LIST: &str = "/api/repos/{owner}/{name}/releases";
const DETAIL: &str = "/api/repos/{owner}/{name}/releases/{tag}";
// Escape path segments so a slash in a tag stays within a single route segment.
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b':')
    .remove(b'=')
    .remove(b'@');

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut collection = get(list);
    let mut item = get(detail);
    if writes {
        collection = collection.post(create);
        item = item.patch(update).delete(delete);
    }
    Router::new()
        .route(LIST, collection)
        .route(DETAIL, item)
        .merge(assets::router(writes))
        .merge(super::builds::router(writes))
}

#[derive(Serialize)]
struct ReleaseDto {
    id: i64,
    tag: String,
    name: String,
    body: String,
    is_draft: bool,
    is_prerelease: bool,
    author: String,
    created_at: String,
    updated_at: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    assets: Vec<AssetDto>,
    builds: Vec<forged_store::BuildArtifact>,
}

impl From<Release> for ReleaseDto {
    fn from(release: Release) -> Self {
        Self {
            id: release.id,
            tag: release.tag,
            name: release.name,
            body: release.body,
            is_draft: release.is_draft,
            is_prerelease: release.is_prerelease,
            author: release.author,
            created_at: timestamp(&release.created_at),
            updated_at: timestamp(&release.updated_at),
            assets: Vec::new(),
            builds: Vec::new(),
        }
    }
}

#[derive(Serialize)]
struct AssetDto {
    id: i64,
    name: String,
    size: i64,
    content_type: String,
    download_count: i64,
    url: String,
    created_at: String,
}

impl AssetDto {
    fn new(repository: &ReadableRepository, tag: &str, asset: ReleaseAsset) -> Self {
        let url = format!(
            "/{}/{}/releases/download/{}/{}",
            utf8_percent_encode(&repository.namespace, PATH_SEGMENT),
            utf8_percent_encode(&repository.name, PATH_SEGMENT),
            utf8_percent_encode(tag, PATH_SEGMENT),
            utf8_percent_encode(&asset.name, PATH_SEGMENT),
        );
        Self {
            id: asset.id,
            name: asset.name,
            size: asset.size,
            content_type: asset.content_type,
            download_count: asset.download_count,
            url,
            created_at: timestamp(&asset.created_at),
        }
    }
}

fn timestamp(value: &str) -> String {
    value
        .parse::<Timestamp>()
        .map(|timestamp| format!("{timestamp:.0}"))
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned())
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, _) = state.authorize(&headers, &owner, &name, false).await?;
    let rows = state
        .store
        .list_releases(repository.id)
        .await
        .map_err(unavailable)?;
    let mut assets = state
        .store
        .repository_release_assets(repository.id)
        .await
        .unwrap_or_else(|error| {
            eprintln!(
                "could not load assets for repository {}: {error:#}",
                repository.id
            );
            Default::default()
        });
    let mut builds = state
        .store
        .release_builds(repository.id, 0)
        .await
        .map_err(unavailable)?;
    let releases: Vec<_> = rows
        .into_iter()
        .map(|release| {
            let mut dto = ReleaseDto::from(release);
            dto.builds = builds.remove(&dto.id).unwrap_or_default();
            if let Some(items) = assets.remove(&dto.id) {
                dto.assets = items
                    .into_iter()
                    .map(|asset| AssetDto::new(&repository, &dto.tag, asset))
                    .collect();
            }
            dto
        })
        .collect();
    Ok(private_response(Json(releases).into_response()))
}

async fn detail(
    State(state): State<RepositoryState>,
    Path((owner, name, tag)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, _) = state.authorize(&headers, &owner, &name, false).await?;
    let release = load_release_from(&state, repository.id, &tag).await?;
    let dto = with_assets(&state, &repository, release).await?;
    Ok(private_response(Json(dto).into_response()))
}

async fn with_assets(
    state: &RepositoryState,
    repository: &ReadableRepository,
    release: Release,
) -> Result<ReleaseDto, Response> {
    let mut dto = ReleaseDto::from(release);
    dto.builds = state
        .store
        .release_builds(repository.id, dto.id)
        .await
        .map_err(unavailable)?
        .remove(&dto.id)
        .unwrap_or_default();
    match state.store.list_release_assets(dto.id).await {
        Ok(assets) => {
            dto.assets = assets
                .into_iter()
                .map(|asset| AssetDto::new(repository, &dto.tag, asset))
                .collect();
        }
        Err(error) => eprintln!("could not load assets for release {}: {error:#}", dto.id),
    }
    Ok(dto)
}

#[derive(Default, Deserialize)]
struct CreateInput {
    #[serde(default)]
    artifact_ids: Vec<i64>,
    tag: Option<String>,
    #[serde(flatten)]
    notes: NotesInput,
}

#[derive(Default, Deserialize)]
struct NotesInput {
    name: Option<String>,
    body: Option<String>,
    is_draft: Option<bool>,
    is_prerelease: Option<bool>,
}

impl NotesInput {
    fn notes(&self) -> ReleaseNotes<'_> {
        ReleaseNotes {
            name: self.name.as_deref().unwrap_or_default(),
            body: self.body.as_deref().unwrap_or_default(),
            is_draft: self.is_draft.unwrap_or_default(),
            is_prerelease: self.is_prerelease.unwrap_or_default(),
        }
    }
}

async fn verify_selection(
    state: &RepositoryState,
    repository: &ReadableRepository,
    actor: &Identity,
    credential: AccountCredential<'_>,
    tag: &str,
    ids: Vec<i64>,
) -> Result<
    (
        Option<forged_git::ReadRepository>,
        Vec<forged_store::VerifiedBuild>,
    ),
    Response,
> {
    if ids.is_empty() {
        return Ok((None, Vec::new()));
    }
    if repository.is_archived || ids.len() > 16 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "cannot attach artifacts",
        ));
    }
    authorize_write(state, repository, actor, credential, tag).await?;
    let open = || state.open_authorized(repository.clone(), Some(actor.id), false);
    let (_, git) = open().await?;
    let sha = super::builds::tag_commit(&git, tag).await?;
    drop(git);
    let mut names = std::collections::HashSet::new();
    let mut builds = Vec::with_capacity(ids.len());
    for id in ids {
        let build = super::builds::verified(state, repository.id, actor.id, id, &sha).await?;
        if !names.insert(build.artifact.name.clone()) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "duplicate artifact name",
            ));
        }
        builds.push(build);
    }
    let (_, git) = open().await?;
    if super::builds::tag_commit(&git, tag).await? != sha {
        return Err(api_error(StatusCode::CONFLICT, "tag changed"));
    }
    Ok((Some(git), builds))
}

async fn create(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = mutation_identity(&state, &headers).await?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if !repository.can_write && !repository.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    let input = read_json::<Option<CreateInput>>(request, usize::MAX)
        .await?
        .unwrap_or_default();
    let tag = input.tag.as_deref().unwrap_or_default();
    let (_git, builds) = verify_selection(
        &state,
        &repository,
        &actor,
        credential,
        tag,
        input.artifact_ids,
    )
    .await?;
    let release = state
        .store
        .publish_builds(
            &repository,
            &actor,
            credential,
            tag,
            input.notes.notes(),
            &builds,
        )
        .await
        .map_err(mutation_error)?;

    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(with_assets(&state, &repository, release).await?),
        )
            .into_response(),
    ))
}

async fn update(
    State(state): State<RepositoryState>,
    Path((owner, name, tag)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = mutation_identity(&state, &headers).await?;
    let (repository, release) = load_release(&state, Some(actor.id), &owner, &name, &tag).await?;
    if !repository.can_write && !repository.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    let input = read_json::<Option<CreateInput>>(request, usize::MAX)
        .await?
        .unwrap_or_default();
    let notes = input.notes.notes();
    let mut ids = input.artifact_ids;
    if !ids.is_empty() || (release.is_draft && !notes.is_draft) {
        let current = state
            .store
            .release_builds(repository.id, release.id)
            .await
            .map_err(unavailable)?;
        if let Some(pinned) = current.get(&release.id) {
            for build in pinned {
                if !ids.contains(&build.id) {
                    ids.push(build.id)
                }
            }
        }
    }
    let (_git, builds) =
        verify_selection(&state, &repository, &actor, credential, &tag, ids).await?;
    let release = state
        .store
        .update_release(&repository, &actor, credential, &release, notes, &builds)
        .await
        .map_err(mutation_error)?;
    Ok(private_response(
        Json(with_assets(&state, &repository, release).await?).into_response(),
    ))
}

async fn delete(
    State(state): State<RepositoryState>,
    Path((owner, name, tag)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = mutation_identity(&state, &headers).await?;
    let (repository, release) = load_release(&state, Some(actor.id), &owner, &name, &tag).await?;
    state
        .store
        .delete_release(&repository, &actor, credential, &release)
        .await
        .map_err(mutation_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn load_release(
    state: &RepositoryState,
    actor_id: Option<i64>,
    owner: &str,
    name: &str,
    tag: &str,
) -> Result<(ReadableRepository, Release), Response> {
    let repository = state.lookup(owner, name, actor_id, false).await?;
    let release = load_release_from(state, repository.id, tag).await?;
    Ok((repository, release))
}

async fn load_release_from(
    state: &RepositoryState,
    repository_id: i64,
    tag: &str,
) -> Result<Release, Response> {
    if tag.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "tag required"));
    }
    state
        .store
        .release_by_tag(repository_id, tag)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "release not found"))
}

pub(super) async fn mutation_identity<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
) -> Result<(Identity, AccountCredential<'a>), Response> {
    let unauthorized = || api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    let (actor, credential) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let credential = match credential {
        write_auth::Credential::Pat => {
            write_auth::bearer_token(headers).map(AccountCredential::PersonalToken)
        }
        write_auth::Credential::Session => {
            write_auth::session_token(headers).map(AccountCredential::BrowserSession)
        }
    }
    .ok_or_else(unauthorized)?;
    Ok((actor, credential))
}

async fn authorize_write(
    state: &RepositoryState,
    repository: &ReadableRepository,
    actor: &Identity,
    credential: AccountCredential<'_>,
    tag: &str,
) -> Result<(), Response> {
    state
        .store
        .authorize_release_write(repository, actor, credential, tag)
        .await
        .map_err(mutation_error)
}

fn mutation_error(error: ReleaseMutationError) -> Response {
    use ReleaseMutationError::*;
    match error {
        CredentialChanged => api_error(
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        AdminOnly => api_error(StatusCode::FORBIDDEN, "admin only"),
        NotFound => api_error(StatusCode::NOT_FOUND, "release not found"),
        TagRequired => api_error(StatusCode::BAD_REQUEST, "tag required"),
        ReleaseChanged => api_error(StatusCode::CONFLICT, "release changed, reload and retry"),
        TagExists => api_error(
            StatusCode::BAD_REQUEST,
            "a release already exists for this tag",
        ),
        Repository(error) => match error {
            PipelineControlError::RepositoryNotFound => {
                api_error(StatusCode::NOT_FOUND, "repo not found")
            }
            PipelineControlError::RepositoryChanged => {
                api_error(StatusCode::CONFLICT, "repository changed; reload and retry")
            }
            PipelineControlError::Forbidden => {
                api_error(StatusCode::FORBIDDEN, "write access required")
            }
            PipelineControlError::ProtectedTag => api_error(
                StatusCode::FORBIDDEN,
                "protected tag requires an authorized publisher",
            ),
            PipelineControlError::TagPolicyUnavailable(error) => {
                eprintln!("could not check release tag protection: {error:#}");
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "could not check tag protection",
                )
            }
            PipelineControlError::Maintenance(_) => api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Forge is in maintenance mode",
            ),
            PipelineControlError::Unavailable(error) => unavailable(error),
            error => {
                eprintln!("release mutation failed: {error:?}");
                api_error(StatusCode::SERVICE_UNAVAILABLE, "release unavailable")
            }
        },
    }
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("release unavailable: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, "release unavailable")
}
