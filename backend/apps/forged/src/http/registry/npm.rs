mod write;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use url::Url;

use super::{
    super::public_urls, Error, RepositoryState, blob, package, private_response, valid_segment,
    viewer,
};

pub(super) fn router(account_writes: bool) -> Router<RepositoryState> {
    let route = get(read);
    Router::new().route(
        "/api/registry/npm/{*path}",
        if account_writes {
            route
                .put(write::handle)
                .delete(write::handle)
                .post(write::handle)
        } else {
            route
        },
    )
}

async fn read(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    let (request, _body) = request.into_parts();
    private_response(
        load(&state, &path, &request)
            .await
            .unwrap_or_else(npm_error),
    )
}

async fn load(state: &RepositoryState, path: &str, request: &Parts) -> Result<Response, Error> {
    if path == "-/ping" {
        return Ok(Json(json!({})).into_response());
    }
    let actor = viewer(state, &request.headers, false).await?;
    if path == "-/whoami" {
        let actor = actor.ok_or(Error::Unauthorized)?;
        return Ok(Json(json!({"username": actor.username})).into_response());
    }
    let parts: Vec<&str> = path.split('/').collect();
    let [scope, name, suffix @ ..] = parts.as_slice() else {
        return Err(Error::Missing);
    };
    let owner = scope.strip_prefix('@').unwrap_or(scope);
    if !valid_segment(owner) || !valid_segment(name) {
        return Err(Error::Invalid);
    }
    let package = package(state, owner, "npm", "", name, actor.as_ref()).await?;
    match suffix {
        [] => {
            let base = public_urls::public_base(&state.public_url, &request.uri, &request.headers)
                .ok_or(Error::Invalid)?;
            let snapshot = state.store.npm_package_state(package.id).await?;
            let full_name = format!("{scope}/{name}");
            let mut metadata = Map::new();
            let mut created = Map::new();
            for version in snapshot.versions {
                let mut entry: Map<String, Value> =
                    serde_json::from_str(&version.metadata).unwrap_or_default();
                entry.insert("name".into(), json!(full_name));
                entry.insert("version".into(), json!(version.version));
                let mut dist = Map::new();
                dist.insert(
                    "tarball".into(),
                    json!(tarball_url(base.clone(), scope, name, &version.version)?),
                );
                if let Some(hash) =
                    blob::sha256(&version.digest).and_then(|digest| hex::decode(digest).ok())
                {
                    dist.insert(
                        "integrity".into(),
                        json!(format!("sha256-{}", STANDARD.encode(hash))),
                    );
                }
                entry.insert("dist".into(), Value::Object(dist));
                created.insert(version.version.clone(), json!(version.uploaded_at));
                metadata.insert(version.version, Value::Object(entry));
            }
            Ok(Json(
                json!({"name": full_name, "_rev": snapshot.revision, "description": package.description,
                "versions": metadata, "dist-tags": snapshot.tags, "time": created}),
            )
            .into_response())
        }
        ["-", tarball] if valid_segment(tarball) => {
            let version = tarball_version(name, tarball).ok_or(Error::Missing)?;
            let version = state
                .store
                .package_version(package.id, version)
                .await?
                .ok_or(Error::Missing)?;
            blob::download(
                state,
                &version.digest,
                Some(version.size),
                &request.method,
                &request.headers,
                blob::BINARY_CONTENT,
            )
            .await
        }
        _ => Err(Error::Missing),
    }
}

fn tarball_version<'a>(name: &str, tarball: &'a str) -> Option<&'a str> {
    let filename = tarball.strip_suffix(".tgz")?;
    Some(
        filename
            .strip_prefix(&format!("{name}-"))
            .unwrap_or(filename),
    )
}

fn tarball_url(mut base: Url, scope: &str, name: &str, version: &str) -> Result<String, Error> {
    if !valid_segment(version) {
        return Err(Error::Unavailable);
    }
    let filename = format!("{name}-{version}.tgz");
    base.path_segments_mut()
        .map_err(|_| Error::Invalid)?
        .pop_if_empty()
        .extend(["api", "registry", "npm", scope, name, "-", &filename]);
    Ok(base.into())
}

fn npm_error(error: Error) -> Response {
    let code = match error {
        Error::Missing => "ENOENT",
        Error::Unauthorized => "EUNAUTHORIZED",
        Error::Invalid => "EBADREQUEST",
        Error::Unavailable => "EUNAVAILABLE",
    };
    npm_failure(error.status(), code, error.message())
}

fn npm_failure(status: StatusCode, code: &str, message: &str) -> Response {
    let mut response = (status, Json(json!({"error": code, "reason": message}))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"forged\""),
        );
    }
    response
}
