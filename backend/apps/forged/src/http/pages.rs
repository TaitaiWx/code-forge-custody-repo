use super::{
    RepositoryState, api_error, browse, private_response, read_json,
    repo_management::{authorize_admin_read, authorize_admin_write, mutation_error, unavailable},
};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, Method, StatusCode, header, uri::Authority},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::PagePublication;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut settings = get(info);
    if writes {
        settings = settings.put(publish).delete(unpublish);
    }
    Router::new()
        .route("/api/repos/{owner}/{name}/pages", settings)
        .route("/-/pages/{id}/", get(root))
        .route("/-/pages/{id}/{*path}", get(file))
}

pub(crate) fn domains(public_url: &str, raw: &str) -> Result<BTreeMap<String, i64>> {
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    let base = url::Url::parse(public_url)?;
    let main = base.host_str().unwrap_or_default().trim_end_matches('.');
    let mut result = BTreeMap::new();
    for value in raw.split(',') {
        let (domain, id) = value
            .trim()
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("expected Pages hostname=repository_id"))?;
        let domain = domain.to_ascii_lowercase();
        let id = id.parse::<i64>()?;
        ensure!(
            id > 0
                && !main.is_empty()
                && domain.contains('.')
                && matches!(url::Host::parse(&domain), Ok(url::Host::Domain(_)))
                && domain.len() <= 253
                && domain.split('.').all(|part| !part.is_empty()
                    && part.len() <= 63
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                && domain != main
                && !main.ends_with(&format!(".{domain}"))
                && !domain.ends_with(&format!(".{main}"))
                && result.insert(domain, id).is_none(),
            "invalid, repeated or non-isolated Pages domain"
        );
    }
    Ok(result)
}

async fn info(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, _) = authorize_admin_read(&state, &headers, &owner, &name).await?;
    let publication = state
        .store
        .page_publication(repo.id)
        .await
        .map_err(unavailable)?;
    let domains: Vec<_> = state
        .pages_domains
        .iter()
        .filter(|(_, id)| **id == repo.id)
        .map(|(name, _)| name)
        .collect();
    Ok(private_response(
        Json(json!({"publication":publication,"domains":domains})).into_response(),
    ))
}

#[derive(Deserialize)]
struct Source {
    branch: String,
    directory: String,
    public_access: bool,
}

fn safe(path: &str) -> bool {
    path.len() <= 4096
        && browse::valid_path(path)
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part.starts_with('.'))
}

fn join(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        name.to_owned()
    } else {
        format!("{directory}/{name}")
    }
}

async fn publish(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let source: Source = read_json(request, 8192).await?;
    let directory = source.directory.trim_matches('/');
    if (!directory.is_empty() && !safe(directory)) || !forged_git::valid_branch_name(&source.branch)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Invalid branch or site directory",
        ));
    }
    if repo.is_private && source.public_access {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Private repositories cannot publish public sites",
        ));
    }
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    let commit = git
        .resolve_stored_branch_commit(&source.branch)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Source branch not found"))?;
    let index = join(directory, "index.html");
    if !browse::object_has_type(&git, &format!("{commit}:{index}"), b"blob\n")
        .await
        .map_err(unavailable)?
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "The selected directory must contain index.html",
        ));
    }
    let page = PagePublication {
        branch: source.branch,
        directory: directory.to_owned(),
        commit_sha: commit,
        public_access: source.public_access,
        published_at: String::new(),
    };
    let page = state
        .store
        .set_page_publication(&repo, &actor, Some(page))
        .await
        .map_err(mutation_error)?;
    Ok(private_response(Json(page).into_response()))
}

async fn unpublish(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, Response> {
    let (repo, actor) = authorize_admin_write(&state, &headers, &owner, &name).await?;
    state
        .store
        .set_page_publication(&repo, &actor, None)
        .await
        .map_err(mutation_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn root(
    State(state): State<RepositoryState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    serve(&state, id, "", Some(&headers))
        .await
        .unwrap_or_else(|e| e)
}

async fn file(
    State(state): State<RepositoryState>,
    Path((id, path)): Path<(i64, String)>,
    headers: HeaderMap,
) -> Response {
    serve(&state, id, &path, Some(&headers))
        .await
        .unwrap_or_else(|e| e)
}

pub(crate) async fn dispatch(
    State(state): State<RepositoryState>,
    req: Request,
    next: Next,
) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<Authority>().ok());
    let Some(authority) = host.as_ref().or_else(|| req.uri().authority()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let name = authority.host().trim_end_matches('.').to_ascii_lowercase();
    let Some(id) = state.pages_domains.get(&name) else {
        return next.run(req).await;
    };
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Ok(path) =
        percent_decode_str(req.uri().path().strip_prefix('/').unwrap_or_default()).decode_utf8()
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut response = serve(&state, *id, &path, None).await.unwrap_or_else(|e| e);
    if req.method() == Method::HEAD {
        *response.body_mut() = axum::body::Body::empty()
    }
    response
}

async fn serve(
    state: &RepositoryState,
    id: i64,
    path: &str,
    headers: Option<&HeaderMap>,
) -> Result<Response, Response> {
    let missing = || StatusCode::NOT_FOUND.into_response();
    let access_error = |error: Response| match error.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => missing(),
        _ => error,
    };
    let name = if path.is_empty() || path.ends_with('/') {
        format!("{path}index.html")
    } else {
        path.to_owned()
    };
    if !safe(&name) {
        return Err(missing());
    }
    let publication = state
        .store
        .page_publication(id)
        .await
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    let repo = state
        .store
        .repository_by_id(id)
        .await
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    let isolated = headers.is_none();
    let empty = HeaderMap::new();
    let (repo, actor) = state
        .authorize(
            headers.unwrap_or(&empty),
            &repo.namespace,
            &repo.name,
            false,
        )
        .await
        .map_err(access_error)?;
    if repo.id != id
        || ((!publication.public_access || repo.is_private)
            && (actor.is_none() || (!repo.is_private && !repo.can_write)))
    {
        return Err(missing());
    }
    let (_, git) = state
        .open_authorized(repo, actor.map(|a| a.id), false)
        .await
        .map_err(access_error)?;
    let object = format!(
        "{}:{}",
        publication.commit_sha,
        join(&publication.directory, &name)
    );
    let body = browse::blob_body(&git, &object)
        .await
        .map_err(unavailable)?
        .ok_or_else(missing)?;
    let mime = super::web::content_type(&name);
    let policy = if isolated {
        "default-src 'self'; img-src 'self' data:; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; worker-src 'none'"
    } else {
        "sandbox; default-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; font-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    };
    let mime = if !isolated && mime.starts_with("text/javascript") {
        "text/plain; charset=utf-8"
    } else {
        mime
    };
    Ok(private_response(
        (
            [
                (header::CONTENT_TYPE, mime),
                (header::CONTENT_SECURITY_POLICY, policy),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::REFERRER_POLICY, "no-referrer"),
            ],
            body,
        )
            .into_response(),
    ))
}

#[cfg(test)]
mod tests {
    use super::domains;

    #[test]
    fn public_pages_require_distinct_hosts() {
        let base = "https://git.corp.test";
        for raw in [
            "git.corp.test=1",
            "corp.test=1",
            "sub.git.corp.test=1",
            "127.0.0.1=1",
            "bad..example.net=2",
            "site.example.net=0",
            "site.example.net=1,SITE.example.net=2",
        ] {
            assert!(domains(base, raw).is_err(), "{raw}");
        }
        let hosts = domains(base, "Site.example.net=2").unwrap();
        assert_eq!(hosts["site.example.net"], 2);
    }
}
