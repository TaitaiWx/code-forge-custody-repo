use std::{collections::HashSet, time::Duration};

use anyhow::Context;
use axum::{
    body::{Body, Bytes, to_bytes},
    extract::{Path, Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::{
    Identity, OciDependency, OciManifestPublication, OciReference, RegistryFile,
    RegistryPublishError, RegistryTarget,
};
use serde::Deserialize;

use super::{
    Action, Error, LEGACY_TRAVERSAL_LIMIT, Manifest, OciObjectKind, RepositoryState, blob,
    error_response, fail, find_legacy_reference, package, parse_route, session, versioned,
    with_digest,
};
use crate::http::{
    registry::{Credential, authenticate_resource, fs::valid_upload_id, upload},
    write_auth,
};

pub(super) struct Coordinates {
    owner: String,
    name: String,
}

impl Coordinates {
    pub(super) fn target<'a>(&'a self, version: &'a str) -> RegistryTarget<'a> {
        RegistryTarget {
            owner: &self.owner,
            registry: "docker",
            scope: "",
            name: &self.name,
            version,
        }
    }

    pub(super) fn url(&self, suffix: &str) -> String {
        format!("/v2/{}/{}{suffix}", self.owner, self.name)
    }
}

pub(super) struct Publisher {
    pub(super) actor: Identity,
    pub(super) credential: Credential,
}

pub(super) enum WriteError {
    Registry(Error),
    InvalidDigest,
    InvalidManifest,
    LargeManifest,
    UploadUnknown,
    Offset(i64),
    Busy,
    Denied,
    Quota,
    MissingReference,
    Method,
}

impl From<Error> for WriteError {
    fn from(error: Error) -> Self {
        Self::Registry(error)
    }
}

impl From<anyhow::Error> for WriteError {
    fn from(error: anyhow::Error) -> Self {
        Error::from(error).into()
    }
}

impl From<RegistryPublishError> for WriteError {
    fn from(error: RegistryPublishError) -> Self {
        match error {
            RegistryPublishError::Denied => Self::Denied,
            RegistryPublishError::QuotaExceeded => Self::Quota,
            RegistryPublishError::UploadMissing => Self::UploadUnknown,
            RegistryPublishError::ReferenceMissing => Self::MissingReference,
            RegistryPublishError::Conflict | RegistryPublishError::Invalid => Self::InvalidManifest,
            RegistryPublishError::Unavailable(error) => error.into(),
        }
    }
}

impl IntoResponse for WriteError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Registry(error) => return fail(error, "NAME_UNKNOWN"),
            Self::InvalidDigest => (
                StatusCode::BAD_REQUEST,
                "DIGEST_INVALID",
                "expected SHA-256 digest does not match",
            ),
            Self::InvalidManifest => (
                StatusCode::BAD_REQUEST,
                "MANIFEST_INVALID",
                "invalid OCI manifest",
            ),
            Self::LargeManifest => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "MANIFEST_INVALID",
                "OCI manifest exceeds size limit",
            ),
            Self::UploadUnknown => (
                StatusCode::NOT_FOUND,
                "BLOB_UPLOAD_UNKNOWN",
                "upload session not found",
            ),
            Self::Offset(_) => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                "BLOB_UPLOAD_INVALID",
                "chunk does not match its upload range",
            ),
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "BLOB_UPLOAD_INVALID",
                "upload is in use",
            ),
            Self::Denied => (
                StatusCode::FORBIDDEN,
                "DENIED",
                "package write access required",
            ),
            Self::Quota => (
                StatusCode::INSUFFICIENT_STORAGE,
                "DENIED",
                "organization storage quota exceeded",
            ),
            Self::MissingReference => (
                StatusCode::BAD_REQUEST,
                "MANIFEST_BLOB_UNKNOWN",
                "manifest references an unavailable object",
            ),
            Self::Method => (
                StatusCode::METHOD_NOT_ALLOWED,
                "UNSUPPORTED",
                "registry operation is unavailable",
            ),
        };
        let mut response = error_response(status, code, message);
        if let Self::Offset(offset) = self {
            response
                .headers_mut()
                .insert(header::RANGE, session::range(offset));
        }
        if matches!(self, Self::Busy) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

enum Operation<'a> {
    Start,
    Session(&'a str),
    Manifest(&'a str),
}

pub(super) fn is_session(path: &str) -> bool {
    matches!(operation(path), Some((_, Operation::Session(_))))
}

fn operation(path: &str) -> Option<(&str, Operation<'_>)> {
    if let Some(name) = path.trim_end_matches('/').strip_suffix("/blobs/uploads") {
        return Some((name, Operation::Start));
    }
    if let Some((name, id)) = path.rsplit_once("/blobs/uploads/")
        && !id.contains('/')
    {
        return Some((name, Operation::Session(id)));
    }
    match parse_route(path) {
        Some((name, Action::Manifest(reference))) => Some((name, Operation::Manifest(reference))),
        _ => None,
    }
}

pub(super) async fn handle(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    respond(&state, &path, request).await
}

pub(super) async fn respond(state: &RepositoryState, path: &str, request: Request) -> Response {
    versioned(
        run(state, path, request)
            .await
            .unwrap_or_else(WriteError::into_response),
    )
}

#[derive(Deserialize)]
struct UploadQuery {
    digest: Option<String>,
}

async fn run(
    state: &RepositoryState,
    path: &str,
    request: Request,
) -> Result<Response, WriteError> {
    let (repository, operation) = operation(path).ok_or(WriteError::Method)?;
    let (owner, name) = repository.split_once('/').ok_or(Error::Missing)?;
    if !valid_name(owner) || !name.split('/').all(valid_name) {
        return Err(Error::Invalid.into());
    }
    let target = Coordinates {
        owner: owner.into(),
        name: name.into(),
    };
    let (parts, body) = request.into_parts();
    let (actor, credential) = authenticate_resource(
        state,
        &parts.headers,
        true,
        forged_store::RegistryResource::Image { owner, name },
    )
    .await?
    .ok_or(Error::Unauthorized)?;
    if matches!(credential, Credential::Session(_))
        && parts.method != Method::GET
        && let Err(response) = write_auth::require_mutation(
            &state.store,
            &actor,
            write_auth::Credential::Session,
            &parts.headers,
        )
        .await
    {
        if response.status() == StatusCode::FORBIDDEN {
            return Err(WriteError::Denied);
        }
        return Err(Error::Unavailable.into());
    }
    if !state
        .store
        .can_publish_registry_file(target.target(""), actor.id, credential.proof())
        .await?
    {
        return Err(WriteError::Denied);
    }
    let publisher = Publisher { actor, credential };
    let tasks = state.uploads.clone().ok_or(Error::Unavailable)?;
    match operation {
        Operation::Start if parts.method == Method::POST => {
            let Query(query) =
                Query::<UploadQuery>::try_from_uri(&parts.uri).map_err(|_| Error::Invalid)?;
            if let Some(expected) = query.digest {
                if blob::sha256(&expected).is_none() {
                    return Err(WriteError::InvalidDigest);
                }
                let root = state.data_dir.join("registry");
                let staged = upload::stage(&root, body).await?;
                if staged.source().digest != expected {
                    return Err(WriteError::InvalidDigest);
                }
                let state = state.clone();
                tasks
                    .spawn(async move {
                        session::publish_blob(&state, &target, &publisher, staged.source(), None)
                            .await?;
                        Ok(blob_created(&target, &expected))
                    })
                    .await
                    .context("join registry blob publication")?
            } else {
                let id = state
                    .store
                    .start_oci_upload(
                        target.target(""),
                        publisher.actor.id,
                        publisher.credential.proof(),
                    )
                    .await?;
                Ok(session::status(&target, &id, 0, StatusCode::ACCEPTED))
            }
        }
        Operation::Session(id)
            if matches!(
                parts.method,
                Method::GET | Method::PATCH | Method::PUT | Method::DELETE
            ) =>
        {
            if !valid_upload_id(id) {
                return Err(WriteError::UploadUnknown);
            }
            let package = package(
                state,
                &target.owner,
                "docker",
                "",
                &target.name,
                Some(&publisher.actor),
            )
            .await?;
            if state
                .store
                .oci_upload_size(id, package.id, publisher.actor.id)
                .await?
                .is_none()
            {
                return Err(WriteError::UploadUnknown);
            }
            let state = state.clone();
            let id = id.to_owned();
            let mutation = match parts.method {
                Method::GET => session::Mutation::Status,
                Method::DELETE => session::Mutation::Cancel,
                Method::PATCH | Method::PUT => {
                    let range = parts
                        .headers
                        .get(header::CONTENT_RANGE)
                        .map(|value| value.to_str().map(str::to_owned))
                        .transpose()
                        .map_err(|_| Error::Invalid)?;
                    let expected = if parts.method == Method::PUT {
                        let Query(query) = Query::<UploadQuery>::try_from_uri(&parts.uri)
                            .map_err(|_| Error::Invalid)?;
                        Some(
                            query
                                .digest
                                .filter(|digest| blob::sha256(digest).is_some())
                                .ok_or(WriteError::InvalidDigest)?,
                        )
                    } else {
                        None
                    };
                    let staged = upload::stage(&state.data_dir.join("registry"), body).await?;
                    session::Mutation::Append {
                        staged,
                        range,
                        expected,
                    }
                }
                _ => return Err(WriteError::Method),
            };
            tasks
                .spawn(async move {
                    session::change(&state, &target, &publisher, package.id, &id, mutation).await
                })
                .await
                .context("join OCI session mutation")?
        }
        Operation::Manifest(reference) if parts.method == Method::PUT => {
            if !valid_tag(reference) && blob::sha256(reference).is_none() {
                return Err(WriteError::InvalidManifest);
            }
            let bytes = to_bytes(body, blob::MANIFEST_LIMIT as usize)
                .await
                .map_err(|error| {
                    if std::error::Error::source(&error)
                        .is_some_and(|cause| cause.is::<http_body_util::LengthLimitError>())
                    {
                        WriteError::LargeManifest
                    } else {
                        WriteError::InvalidManifest
                    }
                })?;
            let document = serde_json::from_slice::<Manifest>(&bytes)
                .map_err(|_| WriteError::InvalidManifest)?;
            let reference = reference.to_owned();
            let state = state.clone();
            tasks
                .spawn(async move {
                    publish_manifest(&state, &target, &publisher, &reference, bytes, document).await
                })
                .await
                .context("join OCI manifest publication")?
        }
        Operation::Manifest(tag) if parts.method == Method::DELETE && valid_tag(tag) => {
            let package = package(
                state,
                &target.owner,
                "docker",
                "",
                &target.name,
                Some(&publisher.actor),
            )
            .await?;
            if !state
                .store
                .delete_oci_tag(
                    target.target(tag),
                    package.id,
                    publisher.actor.id,
                    publisher.credential.proof(),
                )
                .await?
            {
                return Ok(fail(Error::Missing, "MANIFEST_UNKNOWN"));
            }
            Ok(StatusCode::ACCEPTED.into_response())
        }
        _ => Err(WriteError::Method),
    }
}

async fn publish_manifest(
    state: &RepositoryState,
    target: &Coordinates,
    publisher: &Publisher,
    reference: &str,
    bytes: Bytes,
    document: Manifest,
) -> Result<Response, WriteError> {
    let root = state.data_dir.join("registry");
    let staged = upload::stage(&root, Body::from(bytes.clone())).await?;
    let source = staged.source();
    if blob::sha256(reference).is_some() && reference != source.digest {
        return Err(WriteError::InvalidDigest);
    }
    let _gc = upload::publication_lock(&root).await?;
    let package_id = match package(
        state,
        &target.owner,
        "docker",
        "",
        &target.name,
        Some(&publisher.actor),
    )
    .await
    {
        Ok(package) => Some(package.id),
        Err(Error::Missing) => None,
        Err(error) => return Err(error.into()),
    };
    let (dependencies, references) = tokio::time::timeout(
        Duration::from_secs(20),
        resolve_document(state, package_id, &document),
    )
    .await
    .context("resolve OCI manifest references")??;
    let media_type = document.content_type();
    let metadata = std::str::from_utf8(&bytes).map_err(|_| WriteError::InvalidManifest)?;
    let pending = state
        .store
        .prepare_oci_manifest(
            OciManifestPublication {
                file: RegistryFile {
                    target: target.target(reference),
                    digest: source.digest,
                    size: source.size,
                },
                media_type,
                metadata,
                package_id,
                dependencies: &dependencies,
                references: &references,
            },
            publisher.actor.id,
            publisher.credential.proof(),
        )
        .await?;
    let response = created(target, &format!("/manifests/{reference}"), source.digest);
    upload::install_and_commit(&state.store, &root, source, pending).await?;
    Ok(response)
}

async fn resolve_document(
    state: &RepositoryState,
    package: Option<i64>,
    document: &Manifest,
) -> Result<(Vec<OciDependency>, Vec<OciReference>), WriteError> {
    let direct: HashSet<_> = references(document)?.into_iter().collect();
    if direct.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let package = package.ok_or(WriteError::MissingReference)?;
    let mut dependencies = Vec::with_capacity(direct.len());
    let mut roots = HashSet::new();
    for reference in &direct {
        if state
            .store
            .package_has_oci_object(package, &reference.digest, reference.kind)
            .await?
        {
            dependencies.push(OciDependency::Indexed(OciReference {
                digest: reference.digest.clone(),
                kind: reference.kind,
            }));
        } else if let Some(root) =
            find_legacy_reference(state, package, &reference.digest, reference.kind).await?
        {
            if roots.insert(root.clone()) {
                dependencies.push(OciDependency::LegacyRoot(root));
            }
        } else {
            return Err(WriteError::MissingReference);
        }
    }
    let mut pending: Vec<_> = direct.into_iter().collect();
    let mut checked = HashSet::new();
    let mut budget = LEGACY_TRAVERSAL_LIMIT;
    while let Some(reference) = pending.pop() {
        if checked.contains(&reference) {
            continue;
        }
        match reference.kind {
            OciObjectKind::Manifest => {
                let bytes = blob::manifest(state, &reference.digest)
                    .await?
                    .ok_or(WriteError::MissingReference)?;
                budget = budget
                    .checked_sub(bytes.len())
                    .ok_or(WriteError::InvalidManifest)?;
                let child = serde_json::from_slice::<Manifest>(&bytes)
                    .map_err(|_| WriteError::InvalidManifest)?;
                pending.extend(references(&child)?);
            }
            OciObjectKind::Blob => {
                if blob::open(state, &reference.digest).await?.is_none() {
                    return Err(WriteError::MissingReference);
                }
            }
        }
        checked.insert(reference);
    }
    Ok((dependencies, checked.into_iter().collect()))
}

fn references(document: &Manifest) -> Result<Vec<OciReference>, WriteError> {
    let blobs = document
        .config
        .iter()
        .chain(&document.layers)
        .chain(&document.blobs);
    let descriptors = blobs
        .map(|descriptor| (descriptor, OciObjectKind::Blob))
        .chain(
            document
                .manifests
                .iter()
                .map(|descriptor| (descriptor, OciObjectKind::Manifest)),
        );
    let local = descriptors
        .filter(|(d, _)| d.urls.is_empty() && d.data.is_none() && !d.digest.is_empty())
        .map(|(d, kind)| (d.digest.as_str(), kind));
    local
        .chain(
            document
                .fs_layers
                .iter()
                .map(|layer| (layer.blob_sum.as_str(), OciObjectKind::Blob)),
        )
        .map(|(digest, kind)| {
            if blob::sha256(digest).is_none() {
                return Err(WriteError::InvalidManifest);
            }
            Ok(OciReference {
                digest: digest.into(),
                kind,
            })
        })
        .collect()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.starts_with(|character: char| character.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && tag.starts_with(|character: char| character.is_ascii_alphanumeric() || character == '_')
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn blob_created(target: &Coordinates, digest: &str) -> Response {
    created(target, &format!("/blobs/{digest}"), digest)
}

fn created(target: &Coordinates, suffix: &str, digest: &str) -> Response {
    with_digest(
        (
            StatusCode::CREATED,
            [(header::LOCATION, target.url(suffix))],
        )
            .into_response(),
        digest,
    )
}
