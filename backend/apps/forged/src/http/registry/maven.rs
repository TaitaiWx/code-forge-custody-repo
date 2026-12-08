use axum::{
    Router,
    extract::{Path, Request, State},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::RegistryTarget;

use super::{
    Credential, Error, RepositoryState, authenticate, blob, package, private_response, upload,
    valid_segment, viewer,
};
use crate::http::write_auth;

pub(super) fn router(account_writes: bool) -> Router<RepositoryState> {
    let route = get(read);
    Router::new().route(
        "/api/registry/maven/{*path}",
        if account_writes {
            route.put(write)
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
    load(&state, &path, &request)
        .await
        .unwrap_or_else(Error::into_response)
}

struct Coordinates {
    owner: String,
    group: String,
    artifact: String,
    file_version: String,
}

impl Coordinates {
    fn target(&self) -> RegistryTarget<'_> {
        RegistryTarget {
            owner: &self.owner,
            registry: "maven",
            scope: &self.group,
            name: &self.artifact,
            version: &self.file_version,
        }
    }
}

async fn write(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let parts: Vec<_> = path.split('/').collect();
    let [owner, group @ .., artifact, version, filename] = parts.as_slice() else {
        return Err(Error::Invalid.into_response());
    };
    if group.is_empty() || !parts.iter().all(|segment| valid_segment(segment)) {
        return Err(Error::Invalid.into_response());
    }
    let coordinates = Coordinates {
        owner: (*owner).into(),
        group: group.join("."),
        artifact: (*artifact).into(),
        file_version: format!("{version}/{filename}"),
    };
    let (request, body) = request.into_parts();
    let (actor, credential) = authenticate(&state, &request.headers, true)
        .await
        .map_err(Error::into_response)?
        .ok_or_else(|| Error::Unauthorized.into_response())?;
    if matches!(credential, Credential::Session(_)) {
        write_auth::require_mutation(
            &state.store,
            &actor,
            write_auth::Credential::Session,
            &request.headers,
        )
        .await?;
    }
    if !state
        .store
        .can_publish_registry_file(coordinates.target(), actor.id, credential.proof())
        .await
        .map_err(|error| Error::from(error).into_response())?
    {
        return Err(upload::forbidden());
    }
    let tasks = state
        .uploads
        .clone()
        .ok_or_else(|| Error::Unavailable.into_response())?;
    let root = state.data_dir.join("registry");
    let staged = upload::stage(&root, body)
        .await
        .map_err(Error::into_response)?;
    tasks
        .spawn(async move {
            upload::publish(
                &state.store,
                &root,
                coordinates.target(),
                staged,
                "",
                actor.id,
                credential.proof(),
            )
            .await
        })
        .await
        .map_err(|_| Error::Unavailable.into_response())?
        .map_err(upload::upload_error)?;
    Ok(private_response(StatusCode::CREATED.into_response()))
}

async fn load(state: &RepositoryState, path: &str, request: &Parts) -> Result<Response, Error> {
    let parts: Vec<_> = path.split('/').collect();
    if !parts.iter().all(|segment| valid_segment(segment)) {
        return Err(Error::Invalid);
    }
    let actor = viewer(state, &request.headers, false).await?;
    // Look up files stored under a version/filename composite key.
    if let [owner, group @ .., artifact, version, filename] = parts.as_slice()
        && !group.is_empty()
    {
        let group = group.join(".");
        match package(state, owner, "maven", &group, artifact, actor.as_ref()).await {
            Ok(package) => {
                if let Some(version) = state
                    .store
                    .package_version(package.id, &format!("{version}/{filename}"))
                    .await?
                {
                    return blob::download(
                        state,
                        &version.digest,
                        Some(version.size),
                        &request.method,
                        &request.headers,
                        blob::BINARY_CONTENT,
                    )
                    .await;
                }
            }
            Err(Error::Missing) => {}
            Err(error) => return Err(error),
        }
    }
    if let [owner, group @ .., artifact, "maven-metadata.xml"] = parts.as_slice()
        && !group.is_empty()
    {
        let group = group.join(".");
        let package = package(state, owner, "maven", &group, artifact, actor.as_ref()).await?;
        let versions = state.store.package_versions(package.id).await?;
        return artifact_metadata(&group, artifact, &versions);
    }
    Err(Error::Missing)
}

fn artifact_metadata(
    group: &str,
    artifact: &str,
    files: &[forged_store::PackageVersion],
) -> Result<Response, Error> {
    use super::escape_markup;
    use std::{collections::HashSet, fmt::Write};

    let mut seen = HashSet::new();
    let versions: Vec<_> = files
        .iter()
        .filter_map(|file| file.version.split_once('/').map(|(version, _)| version))
        .filter(|version| seen.insert(*version))
        .collect();
    let latest = versions.first().ok_or(Error::Missing)?;
    let mut body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><metadata><groupId>{}</groupId><artifactId>{}</artifactId><versioning><latest>{}</latest>",
        escape_markup(group),
        escape_markup(artifact),
        escape_markup(latest)
    );
    if let Some(release) = versions
        .iter()
        .find(|version| !version.ends_with("-SNAPSHOT"))
    {
        let _ = write!(body, "<release>{}</release>", escape_markup(release));
    }
    body.push_str("<versions>");
    for version in versions {
        let _ = write!(body, "<version>{}</version>", escape_markup(version));
    }
    body.push_str("</versions>");
    if let Some(updated) = files
        .first()
        .and_then(|file| chrono::DateTime::parse_from_rfc3339(&file.uploaded_at).ok())
    {
        let _ = write!(
            body,
            "<lastUpdated>{}</lastUpdated>",
            updated.with_timezone(&chrono::Utc).format("%Y%m%d%H%M%S")
        );
    }
    body.push_str("</versioning></metadata>");
    Ok(private_response(
        (
            [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
            body,
        )
            .into_response(),
    ))
}
