mod session;
mod write;

use std::{collections::HashSet, time::Duration};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, header, request::Parts},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{OciObjectKind, RegistryResource};
use serde::Deserialize;
use serde_json::json;

use super::manifest::{Descriptor, Manifest};
use super::{Error, RepositoryState, blob, package, private_response, valid_segment, viewer};

const API_VERSION: HeaderName = HeaderName::from_static("docker-distribution-api-version");
const CONTENT_DIGEST: HeaderName = HeaderName::from_static("docker-content-digest");
const LEGACY_TRAVERSAL_LIMIT: usize = 64 << 20;

pub(super) fn router(account_writes: bool) -> Router<RepositoryState> {
    let reads = get(read);
    let objects = if account_writes {
        reads
            .post(write::handle)
            .patch(write::handle)
            .put(write::handle)
            .delete(write::handle)
    } else {
        reads
    };
    Router::new()
        .route("/v2", get(ping))
        .route("/v2/", get(ping))
        .route("/v2/_catalog", get(catalog))
        .route("/v2/{*path}", objects)
}

#[derive(Deserialize)]
struct Page {
    n: Option<usize>,
    last: Option<String>,
}

impl Page {
    fn limit(&self) -> usize {
        self.n.unwrap_or(100).clamp(1, 1000)
    }
}

async fn ping(State(state): State<RepositoryState>, headers: HeaderMap) -> Response {
    let result = super::authenticate_resource(&state, &headers, false, RegistryResource::Ping)
        .await
        .and_then(|actor| {
            if actor.is_none() {
                return Err(Error::Unauthorized);
            }
            Ok(Json(json!({})).into_response())
        });
    versioned(result.unwrap_or_else(|error| fail(error, "UNKNOWN")))
}

async fn catalog(
    State(state): State<RepositoryState>,
    Query(page): Query<Page>,
    headers: HeaderMap,
) -> Response {
    versioned(
        catalog_page(&state, &page, &headers)
            .await
            .unwrap_or_else(|error| fail(error, "UNKNOWN")),
    )
}

async fn catalog_page(
    state: &RepositoryState,
    page: &Page,
    headers: &HeaderMap,
) -> Result<Response, Error> {
    let Some(actor) = viewer(state, headers, false).await? else {
        return Ok(Json(json!({"repositories": []})).into_response());
    };
    let packages = state
        .store
        .readable_packages(&actor.username, Some("docker"), Some(&actor))
        .await?;
    let mut names: Vec<_> = packages
        .into_iter()
        .map(|p| format!("{}/{}", p.owner, p.name))
        .filter(|name| page.last.as_ref().is_none_or(|last| name > last))
        .collect();
    names.sort();
    names.truncate(page.limit() + 1);
    Ok(paged(
        names,
        "/v2/_catalog",
        page,
        |names| json!({"repositories": names}),
    ))
}

async fn read(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    Query(page): Query<Page>,
    request: Request,
) -> Response {
    if state.receive.is_some() && request.method() == Method::GET && write::is_session(&path) {
        return write::respond(&state, &path, request).await;
    }
    let Some((repository, action)) = parse_route(&path) else {
        return versioned(fail(Error::Missing, "NAME_UNKNOWN"));
    };
    let Some((owner, name)) = repository.split_once('/') else {
        return versioned(fail(Error::Missing, "NAME_UNKNOWN"));
    };
    if !valid_segment(owner) || !name.split('/').all(valid_segment) {
        return versioned(fail(Error::Invalid, "NAME_INVALID"));
    }
    let (request, _body) = request.into_parts();
    versioned(
        read_object(&state, owner, name, action, &page, &request)
            .await
            .unwrap_or_else(|(error, code)| fail(error, code)),
    )
}

enum Action<'a> {
    Tags,
    Manifest(&'a str),
    Blob(&'a str),
}

fn parse_route(path: &str) -> Option<(&str, Action<'_>)> {
    if let Some(repository) = path.strip_suffix("/tags/list") {
        return Some((repository, Action::Tags));
    }
    let (repository_and_verb, reference) = path.rsplit_once('/')?;
    let (repository, verb) = repository_and_verb.rsplit_once('/')?;
    let action = match verb {
        "manifests" => Action::Manifest(reference),
        "blobs" => Action::Blob(reference),
        _ => return None,
    };
    Some((repository, action))
}

async fn read_object(
    state: &RepositoryState,
    owner: &str,
    name: &str,
    action: Action<'_>,
    page: &Page,
    request: &Parts,
) -> Result<Response, (Error, &'static str)> {
    let actor = super::authenticate_resource(
        state,
        &request.headers,
        false,
        RegistryResource::Image { owner, name },
    )
    .await
    .map(|viewer| viewer.map(|(actor, _)| actor))
    .map_err(|error| (error, "NAME_UNKNOWN"))?;
    let package = package(state, owner, "docker", "", name, actor.as_ref())
        .await
        .map_err(|error| (error, "NAME_UNKNOWN"))?;
    match action {
        Action::Tags => {
            let tags = state
                .store
                .package_tag_page(package.id, page.last.as_deref(), page.limit() as i64 + 1)
                .await
                .map_err(|error| (error.into(), "NAME_UNKNOWN"))?;
            Ok(paged(
                tags,
                request.uri.path(),
                page,
                |tags| json!({"name": format!("{owner}/{name}"), "tags": tags}),
            ))
        }
        Action::Manifest(reference) => read_manifest(state, package.id, reference, &request.method)
            .await
            .map_err(|error| (error, "MANIFEST_UNKNOWN")),
        Action::Blob(digest) => {
            check_membership(state, package.id, digest, OciObjectKind::Blob)
                .await
                .map_err(|error| (error, "BLOB_UNKNOWN"))?;
            let response = blob::download(
                state,
                digest,
                None,
                &request.method,
                &request.headers,
                blob::BINARY_CONTENT,
            )
            .await
            .map_err(|error| (error, "BLOB_UNKNOWN"))?;
            Ok(with_digest(response, digest))
        }
    }
}

async fn read_manifest(
    state: &RepositoryState,
    package_id: i64,
    reference: &str,
    method: &Method,
) -> Result<Response, Error> {
    let digest = if reference.contains(':') {
        check_membership(state, package_id, reference, OciObjectKind::Manifest).await?;
        reference.to_owned()
    } else {
        if !valid_segment(reference) || reference.len() > 128 {
            return Err(Error::Invalid);
        }
        state
            .store
            .package_version(package_id, reference)
            .await?
            .ok_or(Error::Missing)?
            .digest
    };
    let bytes = blob::manifest(state, &digest)
        .await?
        .ok_or(Error::Missing)?;
    let document: Manifest = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static(document.content_type()),
        ),
        (
            header::CONTENT_LENGTH,
            HeaderValue::from(bytes.len() as u64),
        ),
    ];
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    Ok(with_digest((headers, body).into_response(), &digest))
}

fn with_digest(mut response: Response, digest: &str) -> Response {
    response.headers_mut().insert(
        CONTENT_DIGEST,
        digest.parse().expect("validated SHA-256 digest"),
    );
    response
}

async fn check_membership(
    state: &RepositoryState,
    package: i64,
    digest: &str,
    kind: OciObjectKind,
) -> Result<(), Error> {
    if blob::sha256(digest).is_none() {
        return Err(Error::Invalid);
    }
    if state
        .store
        .package_has_oci_object(package, digest, kind)
        .await?
    {
        return Ok(());
    }
    let found = tokio::time::timeout(
        Duration::from_secs(10),
        find_legacy_reference(state, package, digest, kind),
    )
    .await
    .map_err(|_| Error::Unavailable)??;
    if found.is_none() {
        return Err(Error::Missing);
    }
    Ok(())
}

async fn find_legacy_reference(
    state: &RepositoryState,
    package: i64,
    target: &str,
    kind: OciObjectKind,
) -> Result<Option<String>, Error> {
    let mut remaining = LEGACY_TRAVERSAL_LIMIT;
    let mut stack: Vec<_> = state
        .store
        .unindexed_oci_roots(package)
        .await?
        .into_iter()
        .map(|root| (root.clone(), root))
        .collect();
    let mut seen = HashSet::new();
    while let Some((root, digest)) = stack.pop() {
        if blob::sha256(&digest).is_none() || !seen.insert(digest.clone()) {
            continue;
        }
        let bytes = match blob::manifest(state, &digest).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(error) => return Err(error),
        };
        remaining = remaining
            .checked_sub(bytes.len())
            .ok_or(Error::Unavailable)?;
        let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
            continue;
        };
        match kind {
            OciObjectKind::Manifest => {
                if manifest
                    .manifests
                    .iter()
                    .any(|d| d.local_digest() == Some(target))
                {
                    return Ok(Some(root));
                }
            }
            OciObjectKind::Blob => {
                let blobs = manifest
                    .config
                    .iter()
                    .chain(&manifest.layers)
                    .chain(&manifest.blobs);
                if blobs.into_iter().any(|d| d.local_digest() == Some(target))
                    || manifest.fs_layers.iter().any(|d| d.blob_sum == target)
                {
                    return Ok(Some(root));
                }
            }
        }
        stack.extend(
            manifest
                .manifests
                .iter()
                .filter_map(Descriptor::local_digest)
                .map(|digest| (root.clone(), digest.to_owned())),
        );
    }
    Ok(None)
}

fn paged(
    mut values: Vec<String>,
    path: &str,
    page: &Page,
    payload: impl FnOnce(Vec<String>) -> serde_json::Value,
) -> Response {
    let more = values.len() > page.limit();
    values.truncate(page.limit());
    let link = values.last().filter(|_| more).and_then(|last| {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("n", &page.limit().to_string())
            .append_pair("last", last)
            .finish();
        format!("<{path}?{query}>; rel=\"next\"")
            .parse::<HeaderValue>()
            .ok()
    });
    let mut response = Json(payload(values)).into_response();
    if let Some(link) = link {
        response.headers_mut().insert(header::LINK, link);
    }
    response
}

fn versioned(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(API_VERSION, HeaderValue::from_static("registry/2.0"));
    private_response(response)
}

fn fail(error: Error, missing: &str) -> Response {
    let code = match error {
        Error::Missing => missing,
        Error::Unauthorized => "UNAUTHORIZED",
        Error::Invalid => "NAME_INVALID",
        Error::Unavailable => "INTERNAL",
    };
    error_response(error.status(), code, error.message())
}

fn error_response(status: axum::http::StatusCode, code: &str, message: &str) -> Response {
    let mut response = (
        status,
        Json(json!({"errors": [{ "code": code, "message": message }]})),
    )
        .into_response();
    if status == axum::http::StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"forged\""),
        );
    }
    response
}
