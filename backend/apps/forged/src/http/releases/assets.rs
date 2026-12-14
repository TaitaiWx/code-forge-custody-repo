use std::{
    path::{Path as FsPath, PathBuf},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use forged_objectstore::S3;
use forged_store::{
    AccountCredential, Identity, NewReleaseAsset, ReadableRepository, Release, ReleaseAssetAbandon,
    ReleaseAssetReservation, ReleaseAssetUploadError, Store, valid_release_asset_name,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use tempfile::TempPath;
use tokio::{io::AsyncWriteExt, sync::Semaphore, time::timeout};
use tokio_util::sync::CancellationToken;

use super::{authorize_write, load_release, mutation_error, mutation_identity};
use crate::{
    http::{api_error, payloads::release_asset, private_response, repository::RepositoryState},
    object_storage::{publish_pending_local, remove_pending_local},
};

const STAGE_TIMEOUT: Duration = Duration::from_secs(60);
const CLEANUP_POLL: Duration = Duration::from_secs(15);
const CLEANUP_PASS_LIMIT: Duration = Duration::from_secs(90);
const CLEANUP_OBJECT_LIMIT: Duration = Duration::from_secs(15);
const CLEANUP_CONCURRENCY: usize = 8;
const CLEANUP_RETRY: SignedDuration = SignedDuration::from_hours(1);
static RELEASE_UPLOADS: Semaphore = Semaphore::const_new(4);

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut router = Router::new()
        .route(
            "/{owner}/{name}/releases/download/{tag}/{filename}",
            get(release_asset::<false>),
        )
        .route(
            "/api/repos/{owner}/{name}/releases/{tag}/assets/{filename}/digest",
            get(release_asset::<true>),
        );
    if writes {
        router = router.route(
            "/api/repos/{owner}/{name}/releases/{tag}/assets/{filename}",
            put(upload),
        );
    }
    router
}

pub(crate) async fn recover_release_assets(
    store: Store,
    root: PathBuf,
    s3: Option<S3>,
    shutdown: CancellationToken,
) {
    let mut tick = tokio::time::interval(CLEANUP_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = tick.tick() => (),
        }
        let pass = timeout(CLEANUP_PASS_LIMIT, sweep(&store, &root, s3.as_ref()));
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            result = pass => result,
        };
        match result {
            Ok(Ok(())) => (),
            Ok(Err(error)) => eprintln!("release asset cleanup: {error:#}"),
            Err(_) => eprintln!("release asset cleanup reached its time limit"),
        }
    }
}

async fn sweep(store: &Store, root: &FsPath, s3: Option<&S3>) -> anyhow::Result<()> {
    loop {
        let due = store
            .claim_release_asset_deletions(Timestamp::now())
            .await?;
        if due.is_empty() {
            return Ok(());
        }
        stream::iter(due.into_iter().map(|deletion| async move {
            let remove = async {
                if store.release_asset_still_referenced(&deletion).await? {
                    return Ok(());
                }
                let (remote, key) = deletion
                    .object()
                    .ok_or_else(|| anyhow::anyhow!("invalid release asset location"))?;
                if remote {
                    s3.ok_or_else(|| anyhow::anyhow!("S3 is not configured"))?
                        .delete(&key)
                        .await?;
                } else {
                    remove_pending_local(root, &key).await?;
                }
                Ok::<(), anyhow::Error>(())
            };
            let retry = match timeout(CLEANUP_OBJECT_LIMIT, remove).await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => {
                    eprintln!("could not remove release asset {}: {error:#}", deletion.id);
                    Some(Timestamp::now() + CLEANUP_RETRY)
                }
                Err(_) => {
                    eprintln!("release asset removal {} timed out", deletion.id);
                    Some(Timestamp::now() + CLEANUP_RETRY)
                }
            };
            store.finish_release_asset_deletion(&deletion, retry).await
        }))
        .buffer_unordered(CLEANUP_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    }
}

enum UploadCredential {
    Session(String),
    Token(Vec<u8>),
}

impl UploadCredential {
    fn account(&self) -> AccountCredential<'_> {
        match self {
            Self::Session(token) => AccountCredential::BrowserSession(token),
            Self::Token(token) => AccountCredential::PersonalToken(token),
        }
    }
}

struct Publication {
    repository: ReadableRepository,
    actor: Identity,
    credential: UploadCredential,
    release: Release,
    filename: String,
    content_type: String,
}

async fn upload(
    State(state): State<RepositoryState>,
    Path((owner, name, tag, filename)): Path<(String, String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let uploads = state
        .uploads
        .clone()
        .ok_or_else(crate::http::writes_unavailable)?;
    let (actor, credential) = mutation_identity(&state, request.headers()).await?;
    let credential = match credential {
        AccountCredential::BrowserSession(token) => UploadCredential::Session(token.to_owned()),
        AccountCredential::PersonalToken(token) => UploadCredential::Token(token.to_vec()),
    };
    let (repository, release) = load_release(&state, Some(actor.id), &owner, &name, &tag).await?;
    authorize_write(
        &state,
        &repository,
        &actor,
        credential.account(),
        &release.tag,
    )
    .await?;
    if !valid_release_asset_name(&filename) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid filename"));
    }
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|length| length > i64::MAX as u64)
    {
        return Err(too_large());
    }
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let permit = RELEASE_UPLOADS.try_acquire().map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "release upload capacity is in use",
        )
    })?;
    let staged = timeout(STAGE_TIMEOUT, stage(request.into_body()))
        .await
        .map_err(|_| {
            api_error(
                StatusCode::REQUEST_TIMEOUT,
                "release asset upload timed out",
            )
        })??;
    let publication = Publication {
        repository,
        actor,
        credential,
        release,
        filename,
        content_type,
    };
    // A client disconnect must leave the publication task able to complete
    // both the object write and its metadata transaction.
    uploads
        .spawn(async move {
            let _permit = permit;
            publish(state, publication, staged).await
        })
        .await
        .map_err(|error| {
            eprintln!("release asset publication task failed: {error}");
            storage_unavailable()
        })?
}

struct StagedAsset {
    path: TempPath,
    size: i64,
}

async fn stage(body: Body) -> Result<StagedAsset, Response> {
    let file = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
        .await
        .map_err(stage_error)?
        .map_err(stage_error)?;
    let (file, path) = file.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut body = body.into_data_stream();
    let mut size = 0_i64;
    while let Some(bytes) = body.try_next().await.map_err(stage_error)? {
        size = i64::try_from(bytes.len())
            .ok()
            .and_then(|length| size.checked_add(length))
            .ok_or_else(too_large)?;
        file.write_all(&bytes).await.map_err(stage_error)?;
    }
    file.flush().await.map_err(stage_error)?;
    Ok(StagedAsset { path, size })
}

async fn publish(
    state: RepositoryState,
    publication: Publication,
    staged: StagedAsset,
) -> Result<Response, Response> {
    let Publication {
        repository,
        actor,
        credential,
        release,
        filename,
        content_type,
    } = publication;
    let remote = state.s3.is_some();
    let reservation = state
        .store
        .reserve_release_asset(
            &repository,
            &actor,
            credential.account(),
            NewReleaseAsset {
                release_id: release.id,
                tag: &release.tag,
                name: &filename,
                content_type: &content_type,
                size: staged.size,
                remote,
            },
        )
        .await
        .map_err(upload_error)?;
    let published = if let Some(s3) = &state.s3 {
        match timeout(
            reservation.remaining(),
            s3.put_if_absent(reservation.key(), staged.path.as_ref(), staged.size as u64),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => Err(error.into()),
        }
    } else {
        publish_pending_local(
            &state.data_dir.join("release-assets"),
            reservation.key(),
            staged.path.as_ref(),
            reservation.expires_at(),
        )
        .await
        .map_err(Into::into)
    };
    match published {
        Ok(true) => (),
        Ok(false) => {
            // A retried conditional S3 request can encounter the object
            // created by its first attempt after that response was lost.
            let outcome = if remote {
                ReleaseAssetAbandon::PublicationUncertain
            } else {
                ReleaseAssetAbandon::Collision
            };
            abandon(&state.store, &reservation, outcome).await;
            eprintln!("release asset storage key already exists");
            return Err(storage_unavailable());
        }
        Err(error) => {
            eprintln!("could not publish release asset bytes: {error:#}");
            let outcome = if remote {
                // S3 can still be settling a request after a dropped response.
                ReleaseAssetAbandon::PublicationUncertain
            } else {
                ReleaseAssetAbandon::PublicationFinished
            };
            abandon(&state.store, &reservation, outcome).await;
            return Err(storage_unavailable());
        }
    }

    let id = match state
        .store
        .finalize_release_asset(&repository, &actor, credential.account(), &reservation)
        .await
    {
        Ok(id) => id,
        Err(ReleaseAssetUploadError::CommitUncertain(error)) => {
            eprintln!("could not confirm release asset commit: {error:#}");
            match state.store.recover_release_asset(&reservation).await {
                Ok(Some(id)) => id,
                Ok(None) => {
                    abandon(
                        &state.store,
                        &reservation,
                        ReleaseAssetAbandon::PublicationFinished,
                    )
                    .await;
                    return Err(storage_unavailable());
                }
                Err(error) => {
                    // Either the object is visible or the durable queue owns it.
                    eprintln!("could not resolve release asset commit: {error:#}");
                    return Err(storage_unavailable());
                }
            }
        }
        Err(error) => {
            abandon(
                &state.store,
                &reservation,
                ReleaseAssetAbandon::PublicationFinished,
            )
            .await;
            return Err(upload_error(error));
        }
    };
    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(serde_json::json!({"id": id, "size": staged.size})),
        )
            .into_response(),
    ))
}

async fn abandon(
    store: &Store,
    reservation: &ReleaseAssetReservation,
    outcome: ReleaseAssetAbandon,
) {
    if let Err(error) = store.abandon_release_asset(reservation, outcome).await {
        eprintln!("could not release the upload reservation: {error:#}");
    }
}

fn too_large() -> Response {
    api_error(StatusCode::PAYLOAD_TOO_LARGE, "release asset is too large")
}

fn storage_unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "release storage unavailable",
    )
}

fn stage_error(error: impl std::fmt::Display) -> Response {
    eprintln!("could not stage release asset: {error}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not write release asset",
    )
}

fn upload_error(error: ReleaseAssetUploadError) -> Response {
    match error {
        ReleaseAssetUploadError::Rejected(error) => mutation_error(error),
        ReleaseAssetUploadError::InvalidAsset => {
            api_error(StatusCode::BAD_REQUEST, "invalid asset")
        }
        ReleaseAssetUploadError::QuotaExceeded => {
            api_error(StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded")
        }
        ReleaseAssetUploadError::Expired => api_error(
            StatusCode::CONFLICT,
            "upload reservation expired; retry the upload",
        ),
        ReleaseAssetUploadError::Database(error) => {
            eprintln!("could not record release asset: {error:#}");
            storage_unavailable()
        }
        ReleaseAssetUploadError::CommitUncertain(error) => {
            eprintln!("could not confirm release asset commit: {error:#}");
            storage_unavailable()
        }
    }
}
