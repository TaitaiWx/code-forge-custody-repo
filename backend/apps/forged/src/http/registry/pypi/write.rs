use std::path::Path as FilePath;

use axum::{
    extract::{FromRequest, Multipart, Path, Request, State, multipart::Field},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use forged_store::RegistryTarget;

use super::{
    Error, RepositoryState, private_response, project_name, stored_project, valid_segment,
};
use crate::http::registry::{
    blob, publisher,
    upload::{self, Staged, StagingWriter},
};

pub(super) async fn upload_default(
    State(state): State<RepositoryState>,
    request: Request,
) -> Response {
    run(state, None, request)
        .await
        .unwrap_or_else(|response| response)
}

pub(super) async fn upload_owner(
    State(state): State<RepositoryState>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    let owner = path.strip_suffix('/').unwrap_or(&path);
    if !valid_segment(owner) {
        return Error::Missing.into_response();
    }
    run(state, Some(owner.to_owned()), request)
        .await
        .unwrap_or_else(|response| response)
}

struct Distribution {
    name: String,
    version: String,
    filename: String,
    file: Staged,
}

async fn run(
    state: RepositoryState,
    owner: Option<String>,
    request: Request,
) -> Result<Response, Response> {
    let (actor, credential) = publisher(&state, request.headers()).await?;
    let owner = owner.unwrap_or_else(|| actor.username.clone());
    let namespace = RegistryTarget {
        owner: &owner,
        registry: "pypi",
        scope: "",
        name: "",
        version: "",
    };
    if !state
        .store
        .can_publish_registry_file(namespace, actor.id, credential.proof())
        .await
        .map_err(|error| Error::from(error).into_response())?
    {
        return Err(upload::forbidden());
    }
    let root = state.data_dir.join("registry");
    let fields = Multipart::from_request(request, &state)
        .await
        .map_err(|_| Error::Invalid.into_response())?;
    let distribution = stage_distribution(&root, fields)
        .await
        .map_err(Error::into_response)?;
    let name = stored_project(&state, &owner, &distribution.name, Some(&actor))
        .await
        .map_err(Error::into_response)?;
    let tasks = state
        .uploads
        .clone()
        .ok_or_else(|| Error::Unavailable.into_response())?;
    tasks
        .spawn(async move {
            upload::publish(
                &state.store,
                &root,
                RegistryTarget {
                    owner: &owner,
                    registry: "pypi",
                    scope: "",
                    name: &name,
                    version: &distribution.filename,
                },
                distribution.file,
                &distribution.version,
                actor.id,
                credential.proof(),
            )
            .await
        })
        .await
        .map_err(|_| Error::Unavailable.into_response())?
        .map_err(upload::upload_error)?;
    Ok(private_response((StatusCode::OK, "OK").into_response()))
}

async fn stage_distribution(root: &FilePath, mut fields: Multipart) -> Result<Distribution, Error> {
    let mut name = None;
    let mut version = None;
    let mut checksum = None;
    let mut file = None;
    while let Some(mut field) = fields.next_field().await.map_err(|_| Error::Invalid)? {
        let value = match field.name() {
            Some("name") => &mut name,
            Some("version") => &mut version,
            Some("sha256_digest") => &mut checksum,
            Some("content") => {
                if file.is_some() {
                    return Err(Error::Invalid);
                }
                let filename = field
                    .file_name()
                    .and_then(|name| name.rsplit(['/', '\\']).next())
                    .filter(|name| valid_segment(name))
                    .ok_or(Error::Invalid)?
                    .to_owned();
                let mut staging = StagingWriter::new(root).await?;
                while let Some(chunk) = field.chunk().await.map_err(|_| Error::Invalid)? {
                    staging.write(&chunk).await?;
                }
                file = Some((filename, staging.finish().await?));
                continue;
            }
            _ => continue,
        };
        if value.is_some() || field.file_name().is_some() {
            return Err(Error::Invalid);
        }
        *value = Some(metadata(field).await?);
    }
    let (filename, file) = file.ok_or(Error::Invalid)?;
    let source = file.source();
    if source.size == 0
        || checksum.is_some_and(|checksum| {
            !blob::sha256(source.digest)
                .is_some_and(|digest| digest.eq_ignore_ascii_case(&checksum))
        })
    {
        return Err(Error::Invalid);
    }
    let name = name
        .filter(|name| project_name(name).is_some())
        .ok_or(Error::Invalid)?;
    let version = version
        .filter(|version| valid_segment(version) && !version.contains('\0'))
        .ok_or(Error::Invalid)?;
    Ok(Distribution {
        name,
        version,
        filename,
        file,
    })
}

async fn metadata(mut field: Field<'_>) -> Result<String, Error> {
    let mut data = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|_| Error::Invalid)? {
        if chunk.len() > 1024 - data.len() {
            return Err(Error::Invalid);
        }
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).map_err(|_| Error::Invalid)
}
