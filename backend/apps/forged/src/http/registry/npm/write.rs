use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path as FilePath,
};

use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    extract::{Path, Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use forged_store::{Identity, NpmRelease, NpmRevisionChange, RegistryPublishError, RegistryTarget};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha512};

use super::{
    Error, RepositoryState, npm_error, npm_failure, package, private_response, tarball_version,
    valid_segment,
};
use crate::http::registry::{
    Credential, publisher,
    upload::{self, Staged, StagingWriter},
};

const BODY_LIMIT: usize = 200 << 20;

struct Coordinates {
    owner: String,
    name: String,
}

impl Coordinates {
    fn target(&self) -> RegistryTarget<'_> {
        RegistryTarget {
            owner: &self.owner,
            registry: "npm",
            scope: "",
            name: &self.name,
            version: "",
        }
    }

    fn matches_name(&self, name: &str) -> bool {
        let (scope, package) = name.split_once('/').unwrap_or(("", name));
        package == self.name
            && (scope.is_empty() || scope.strip_prefix('@').unwrap_or(scope) == self.owner)
    }
}

#[derive(Deserialize)]
struct Publish<'a> {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    versions: BTreeMap<String, Map<String, Value>>,
    #[serde(rename = "dist-tags", default)]
    tags: BTreeMap<String, String>,
    #[serde(rename = "_attachments", borrow)]
    attachments: BTreeMap<String, Attachment<'a>>,
}

#[derive(Deserialize)]
struct Attachment<'a> {
    #[serde(borrow)]
    data: Cow<'a, str>,
    length: Option<i64>,
}

#[derive(Deserialize)]
struct Revision {
    versions: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(rename = "dist-tags", default)]
    tags: BTreeMap<String, String>,
}

struct StagedRelease {
    version: String,
    metadata: String,
    file: Staged,
}

pub(super) async fn handle(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    private_response(
        run(state, path, request)
            .await
            .unwrap_or_else(|response| response),
    )
}

async fn run(state: RepositoryState, path: String, request: Request) -> Result<Response, Response> {
    let (parts, body) = request.into_parts();
    if path == "-/v1/login" && parts.method == Method::POST {
        use crate::http::registry::viewer;
        viewer(&state, &parts.headers, false)
            .await
            .map_err(npm_error)?
            .ok_or_else(|| {
                npm_failure(
                    StatusCode::UNAUTHORIZED,
                    "EUNAUTHORIZED",
                    "use a registry token",
                )
            })?;
        return Ok((
            StatusCode::CREATED,
            Json(json!({"ok": true,
            "token": "(use the token shown when you created it; not regenerable here)"})),
        )
            .into_response());
    }
    let path_parts: Vec<_> = path.split('/').collect();
    let [scope, name, remainder @ ..] = path_parts.as_slice() else {
        return Err(npm_error(Error::Missing));
    };
    let owner = scope.strip_prefix('@').unwrap_or(scope);
    if !valid_segment(owner) || !valid_segment(name) {
        return Err(npm_error(Error::Invalid));
    }
    let coordinates = Coordinates {
        owner: owner.into(),
        name: (*name).into(),
    };
    let (actor, credential) = publisher(&state, &parts.headers)
        .await
        .map_err(|response| {
            if response.status() == StatusCode::UNAUTHORIZED {
                npm_error(Error::Unauthorized)
            } else {
                response
            }
        })?;
    if !state
        .store
        .can_publish_registry_file(coordinates.target(), actor.id, credential.proof())
        .await
        .map_err(|error| npm_error(error.into()))?
    {
        return Err(npm_publish_error(RegistryPublishError::Denied));
    }
    match (parts.method, remainder) {
        (Method::PUT, []) => {
            publish(
                state,
                coordinates,
                actor,
                credential,
                read_body(body).await?,
            )
            .await
        }
        (method, ["-rev", revision]) if matches!(method, Method::DELETE | Method::PUT) => {
            if !valid_segment(revision) {
                return Err(npm_error(Error::Invalid));
            }
            let revision = (*revision).to_owned();
            let target = lookup(&state, &coordinates, &actor).await?;
            if method == Method::DELETE {
                state
                    .store
                    .change_npm_revision(
                        coordinates.target(),
                        target,
                        &revision,
                        NpmRevisionChange::RemoveAll,
                        actor.id,
                        credential.proof(),
                    )
                    .await
                    .map_err(npm_publish_error)?;
            } else {
                let body = read_body(body).await?;
                let input: Revision =
                    serde_json::from_slice(&body).map_err(|_| npm_error(Error::Invalid))?;
                validate_tags(&input.tags)?;
                let versions = input.versions.into_keys().collect::<BTreeSet<_>>();
                state
                    .store
                    .change_npm_revision(
                        coordinates.target(),
                        target,
                        &revision,
                        NpmRevisionChange::Retain {
                            versions: &versions,
                            tags: &input.tags,
                        },
                        actor.id,
                        credential.proof(),
                    )
                    .await
                    .map_err(npm_publish_error)?;
            }
            Ok(Json(json!({"ok": true})).into_response())
        }
        (Method::DELETE, ["-", tarball, "-rev", revision])
            if valid_segment(tarball) && valid_segment(revision) =>
        {
            let version = tarball_version(&coordinates.name, tarball)
                .ok_or_else(|| npm_error(Error::Invalid))?;
            let target = lookup(&state, &coordinates, &actor).await?;
            state
                .store
                .change_npm_revision(
                    coordinates.target(),
                    target,
                    revision,
                    NpmRevisionChange::AcknowledgeTarball(version),
                    actor.id,
                    credential.proof(),
                )
                .await
                .map_err(npm_publish_error)?;
            Ok(Json(json!({"ok": true})).into_response())
        }
        _ => Err(npm_failure(
            StatusCode::METHOD_NOT_ALLOWED,
            "EMETHOD",
            "npm operation is unavailable",
        )),
    }
}

async fn lookup(
    state: &RepositoryState,
    coordinates: &Coordinates,
    actor: &Identity,
) -> Result<i64, Response> {
    Ok(package(
        state,
        &coordinates.owner,
        "npm",
        "",
        &coordinates.name,
        Some(actor),
    )
    .await
    .map_err(npm_error)?
    .id)
}

async fn read_body(body: Body) -> Result<Bytes, Response> {
    to_bytes(body, BODY_LIMIT).await.map_err(|error| {
        if std::error::Error::source(&error)
            .is_some_and(|cause| cause.is::<http_body_util::LengthLimitError>())
        {
            npm_failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "ETOOLARGE",
                "npm request exceeds 200 MiB",
            )
        } else {
            npm_error(Error::Invalid)
        }
    })
}

async fn publish(
    state: RepositoryState,
    coordinates: Coordinates,
    actor: Identity,
    credential: Credential,
    body: Bytes,
) -> Result<Response, Response> {
    let Publish {
        name,
        description,
        versions,
        mut tags,
        attachments,
    } = serde_json::from_slice(&body).map_err(|_| npm_error(Error::Invalid))?;
    if (!name.is_empty() && !coordinates.matches_name(&name))
        || versions.is_empty()
        || description.len() > 64 * 1024
        || description.contains('\0')
    {
        return Err(npm_error(Error::Invalid));
    }
    validate_tags(&tags)?;
    let root = state.data_dir.join("registry");
    let mut releases = Vec::with_capacity(versions.len());
    let mut used = BTreeSet::new();
    let mut latest: Option<(semver::Version, String)> = None;
    for (version, metadata) in versions {
        let parsed = semver::Version::parse(&version).map_err(|_| npm_error(Error::Invalid))?;
        if !valid_segment(&version)
            || version.len() > 128
            || metadata
                .get("version")
                .is_some_and(|value| value.as_str() != Some(version.as_str()))
            || metadata.get("name").is_some_and(|value| {
                !value
                    .as_str()
                    .is_some_and(|name| coordinates.matches_name(name))
            })
        {
            return Err(npm_error(Error::Invalid));
        }
        let (key, attachment) = attachment(&attachments, &coordinates, &version)?;
        if !used.insert(key) {
            return Err(npm_error(Error::Invalid));
        }
        let file = stage_tarball(&root, attachment, metadata.get("dist")).await?;
        let metadata = serde_json::to_string(&metadata).map_err(|_| npm_error(Error::Invalid))?;
        if latest.as_ref().is_none_or(|(current, _)| &parsed > current) {
            latest = Some((parsed, version.clone()));
        }
        releases.push(StagedRelease {
            version,
            metadata,
            file,
        });
    }
    if attachments
        .keys()
        .any(|name| name.ends_with(".tgz") && !used.contains(name))
    {
        return Err(npm_failure(
            StatusCode::BAD_REQUEST,
            "EBADTAR",
            "a tarball has no matching npm version",
        ));
    }
    if tags.is_empty()
        && let Some((_, version)) = latest
    {
        tags.insert("latest".into(), version);
    }
    drop(attachments);
    drop(body);
    let tasks = state
        .uploads
        .clone()
        .ok_or_else(|| npm_error(Error::Unavailable))?;
    tasks
        .spawn(async move {
            let _gc = upload::publication_lock(&root).await?;
            let metadata: Vec<_> = releases
                .iter()
                .map(|release| {
                    let source = release.file.source();
                    NpmRelease {
                        version: &release.version,
                        digest: source.digest,
                        size: source.size,
                        metadata: &release.metadata,
                    }
                })
                .collect();
            let pending = state
                .store
                .prepare_npm_release(
                    coordinates.target(),
                    &metadata,
                    &description,
                    &tags,
                    actor.id,
                    credential.proof(),
                )
                .await?;
            let sources: Vec<_> = releases
                .iter()
                .map(|release| release.file.source())
                .collect();
            upload::install_batch_and_commit(&state.store, &root, &sources, pending).await
        })
        .await
        .map_err(|_| npm_error(Error::Unavailable))?
        .map_err(npm_publish_error)?;
    Ok((StatusCode::CREATED, Json(json!({"ok": true}))).into_response())
}

fn validate_tags(tags: &BTreeMap<String, String>) -> Result<(), Response> {
    if tags.iter().all(|(tag, version)| {
        !tag.is_empty()
            && tag.len() <= 128
            && tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            && valid_segment(version)
            && version.len() <= 128
    }) {
        Ok(())
    } else {
        Err(npm_error(Error::Invalid))
    }
}

fn attachment<'a, 'b>(
    attachments: &'a BTreeMap<String, Attachment<'b>>,
    target: &Coordinates,
    version: &str,
) -> Result<(&'a String, &'a Attachment<'b>), Response> {
    let filename = format!("{}-{version}.tgz", target.name);
    let mut candidates = attachments.iter().filter(|(key, _)| {
        let (scope, tail) = key.split_once('/').unwrap_or(("", key.as_str()));
        tail == filename
            && (scope.is_empty() || scope.strip_prefix('@').unwrap_or(scope) == target.owner)
    });
    match (candidates.next(), candidates.next()) {
        (Some(attachment), None) => Ok(attachment),
        _ => Err(npm_failure(
            StatusCode::BAD_REQUEST,
            "EBADTAR",
            "npm version must have exactly one matching tarball",
        )),
    }
}

async fn stage_tarball(
    root: &FilePath,
    attachment: &Attachment<'_>,
    dist: Option<&Value>,
) -> Result<Staged, Response> {
    const CHUNK: usize = 64 * 1024;
    let malformed = || {
        npm_failure(
            StatusCode::BAD_REQUEST,
            "EBADTAR",
            "invalid npm tarball or checksum",
        )
    };
    let mut staging = StagingWriter::new(root).await.map_err(npm_error)?;
    let mut sha1 = Sha1::new();
    let mut sha512 = Sha512::new();
    let mut buffer = vec![0; CHUNK];
    let mut encoded = attachment.data.as_bytes().chunks(CHUNK).peekable();
    while let Some(chunk) = encoded.next() {
        if encoded.peek().is_some() && chunk.contains(&b'=') {
            return Err(malformed());
        }
        let len = STANDARD
            .decode_slice(chunk, &mut buffer)
            .map_err(|_| malformed())?;
        let decoded = &buffer[..len];
        sha1.update(decoded);
        sha512.update(decoded);
        staging.write(decoded).await.map_err(npm_error)?;
    }
    let staged = staging.finish().await.map_err(npm_error)?;
    let source = staged.source();
    let sha1 = sha1.finalize();
    let sha512 = sha512.finalize();
    if attachment
        .length
        .is_some_and(|expected| expected != source.size)
        || source.size == 0
    {
        return Err(malformed());
    }
    if let Some(dist) = dist {
        if let Some(shasum) = dist.get("shasum")
            && !shasum
                .as_str()
                .is_some_and(|sum| sum.eq_ignore_ascii_case(&hex::encode(sha1)))
        {
            return Err(malformed());
        }
        if let Some(integrity) = dist.get("integrity") {
            let sha256 = crate::http::registry::blob::sha256(source.digest)
                .and_then(|hash| hex::decode(hash).ok())
                .ok_or_else(malformed)?;
            let values = [
                ("sha512", sha512.as_slice()),
                ("sha256", sha256.as_slice()),
                ("sha1", sha1.as_slice()),
            ];
            let integrity = integrity.as_str().ok_or_else(malformed)?;
            let matches = values.iter().find_map(|(algorithm, expected)| {
                let (mut present, mut valid) = (false, false);
                for token in integrity.split_whitespace() {
                    if let Some((name, sum)) = token.split_once('-')
                        && name == *algorithm
                    {
                        present = true;
                        valid |= STANDARD
                            .decode(sum.split('?').next().unwrap_or_default())
                            .is_ok_and(|value| value == *expected);
                    }
                }
                present.then_some(valid)
            });
            if matches != Some(true) {
                return Err(malformed());
            }
        }
    }
    Ok(staged)
}

fn npm_publish_error(error: RegistryPublishError) -> Response {
    match error {
        RegistryPublishError::Denied => npm_failure(
            StatusCode::FORBIDDEN,
            "EFORBIDDEN",
            "package write access required",
        ),
        RegistryPublishError::QuotaExceeded => npm_failure(
            StatusCode::INSUFFICIENT_STORAGE,
            "EQUOTA",
            "organization storage quota exceeded",
        ),
        RegistryPublishError::Conflict => npm_failure(
            StatusCode::CONFLICT,
            "ECONFLICT",
            "npm revision changed or the package version already exists",
        ),
        RegistryPublishError::Invalid => npm_error(Error::Invalid),
        RegistryPublishError::UploadMissing | RegistryPublishError::ReferenceMissing => {
            npm_error(Error::Missing)
        }
        RegistryPublishError::Unavailable(error) => npm_error(error.into()),
    }
}
