mod write;

use std::{collections::HashMap, fmt::Write};

use axum::{
    Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{Identity, PackageAccess};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

use super::{
    Error, RepositoryState, blob, escape_markup, package, private_response, valid_segment, viewer,
};

pub(super) fn router(account_writes: bool) -> Router<RepositoryState> {
    let route = Router::new();
    if account_writes {
        route
            .route(
                "/api/registry/pypi",
                post(write::upload_default).layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/registry/pypi/",
                post(write::upload_default).layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/registry/pypi/{*path}",
                get(read)
                    .post(write::upload_owner)
                    .layer(DefaultBodyLimit::disable()),
            )
    } else {
        route.route("/api/registry/pypi/{*path}", get(read))
    }
}

async fn read(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    let (request, _body) = request.into_parts();
    load(&state, &path, &request)
        .await
        .unwrap_or_else(Error::into_response)
}

async fn load(state: &RepositoryState, path: &str, request: &Parts) -> Result<Response, Error> {
    let parts: Vec<_> = path.trim_end_matches('/').split('/').collect();
    if !parts.iter().all(|segment| valid_segment(segment)) {
        return Err(Error::Invalid);
    }
    let actor = viewer(state, &request.headers, false).await?;
    match parts.as_slice() {
        ["simple", owner] => {
            let packages = state
                .store
                .readable_packages(owner, Some("pypi"), actor.as_ref())
                .await?;
            let mut aliases = HashMap::new();
            for package in &packages {
                if let Some(name) = project_name(&package.name) {
                    *aliases.entry(name).or_insert(0usize) += 1;
                }
            }
            let mut links = String::new();
            for package in packages {
                let name = project_name(&package.name)
                    .filter(|name| aliases.get(name) == Some(&1))
                    .unwrap_or_else(|| package.name.clone());
                let path = format!(
                    "/api/registry/pypi/simple/{}/{}/",
                    segment(owner),
                    segment(&name)
                );
                let _ = writeln!(
                    links,
                    "<a href=\"{path}\">{}</a>",
                    escape_markup(&package.name)
                );
            }
            Ok(index(&format!("Packages of {owner}"), &links))
        }
        ["simple", owner, name] => {
            let stored = stored_project(state, owner, name, actor.as_ref()).await?;
            let package = package(state, owner, "pypi", "", &stored, actor.as_ref()).await?;
            let versions = state.store.package_versions(package.id).await?;
            let mut links = String::new();
            for version in versions {
                if let Some(hash) = blob::sha256(&version.digest) {
                    let path = format!(
                        "/api/registry/pypi/files/{}/{}/{}#sha256={hash}",
                        segment(owner),
                        segment(&package.name),
                        segment(&version.version)
                    );
                    let _ = writeln!(
                        links,
                        "<a href=\"{path}\">{}</a>",
                        escape_markup(&version.version)
                    );
                }
            }
            Ok(index(&format!("Files of {owner}/{name}"), &links))
        }
        ["files", owner, name, filename] => {
            let stored = stored_project(state, owner, name, actor.as_ref()).await?;
            let package = package(state, owner, "pypi", "", &stored, actor.as_ref()).await?;
            let version = state
                .store
                .package_version(package.id, filename)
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

fn project_name(value: &str) -> Option<String> {
    if !valid_segment(value)
        || !value.starts_with(|character: char| character.is_ascii_alphanumeric())
        || !value.ends_with(|character: char| character.is_ascii_alphanumeric())
    {
        return None;
    }
    let mut name = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'.' | b'_' | b'-' => {
                if !name.ends_with('-') {
                    name.push('-');
                }
            }
            byte if byte.is_ascii_alphanumeric() => name.push(byte.to_ascii_lowercase().into()),
            _ => return None,
        }
    }
    Some(name)
}

async fn stored_project(
    state: &RepositoryState,
    owner: &str,
    requested: &str,
    actor: Option<&Identity>,
) -> Result<String, Error> {
    match state
        .store
        .package_access(owner, "pypi", "", requested, actor)
        .await?
    {
        PackageAccess::Readable(package) => return Ok(package.name),
        PackageAccess::Private => return Err(Error::Unauthorized),
        PackageAccess::Missing => {}
    }
    let canonical = project_name(requested).ok_or(Error::Missing)?;
    let packages = state
        .store
        .readable_packages(owner, Some("pypi"), actor)
        .await?;
    let mut aliases = packages
        .into_iter()
        .filter(|package| project_name(&package.name).as_ref() == Some(&canonical));
    match (aliases.next(), aliases.next()) {
        (Some(package), None) => Ok(package.name),
        (None, _) => Ok(canonical),
        _ => Err(Error::Invalid),
    }
}

fn segment(value: &str) -> impl std::fmt::Display + '_ {
    utf8_percent_encode(value, NON_ALPHANUMERIC)
}

fn index(title: &str, links: &str) -> Response {
    private_response(
        (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!(
                "<!doctype html><html><head><title>{}</title></head><body>{links}</body></html>",
                escape_markup(title)
            ),
        )
            .into_response(),
    )
}
