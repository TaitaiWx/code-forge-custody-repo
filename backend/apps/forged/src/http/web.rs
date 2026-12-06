use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;

static ASSETS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

pub(crate) fn has_frontend() -> bool {
    asset("index.html").is_some_and(|html| !html.is_empty())
        && ASSETS.iter().any(|(name, data)| {
            name.starts_with("assets/") && name.ends_with(".js") && !data.is_empty()
        })
}

const NO_FRONTEND: &str = "<!doctype html><meta charset=utf-8><title>forged</title>\
    <main><h1>Forge</h1><p>Build Forge with <code>make build</code> to embed the web frontend.</p></main>";

pub(super) async fn fallback(uri: Uri, method: Method, headers: HeaderMap) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return super::api_error(StatusCode::NOT_FOUND, "not found");
    }
    let Ok(path) = percent_decode_str(uri.path()).decode_utf8() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = path.trim_start_matches('/');
    if path.split('/').any(|component| {
        matches!(component, "." | "..")
            || component.contains('\\')
            || component.chars().any(char::is_control)
    }) {
        return StatusCode::NOT_FOUND.into_response();
    }

    if let Some(asset) = asset(path) {
        return serve(path, asset, method);
    }
    // Browser navigation may fall back to the SPA. Missing assets, API and Git
    // endpoints need real 404 responses to keep clients from receiving HTML.
    if path == "api"
        || path.starts_with("api/")
        || path.starts_with("internal/")
        || path.starts_with("assets/")
        || path.starts_with("api-docs/")
        || git_path(uri.path())
    {
        return super::api_error(StatusCode::NOT_FOUND, "not found");
    }
    if headers.get(header::ACCEPT).is_some_and(|value| {
        value.to_str().is_ok_and(|value| {
            !value.split(',').any(|kind| {
                matches!(
                    kind.split(';').next().unwrap_or_default().trim(),
                    "text/html" | "*/*" | "text/*"
                )
            })
        })
    }) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = serve(
        "index.html",
        asset("index.html").unwrap_or(NO_FRONTEND.as_bytes()),
        method,
    );
    if matches!(path.trim_end_matches('/'), "reset" | "verify-email") {
        response.headers_mut().insert(
            header::REFERRER_POLICY,
            axum::http::HeaderValue::from_static("no-referrer"),
        );
        return super::private_response(response);
    }
    response
}

fn git_path(path: &str) -> bool {
    let mut segments = path.trim_start_matches('/').split('/');
    let _owner = segments.next();
    segments.next().is_some_and(|repo| {
        percent_decode_str(repo)
            .decode_utf8()
            .is_ok_and(|repo| repo.ends_with(".git"))
    }) && matches!(
        segments.next(),
        Some("info" | "objects" | "HEAD" | "git-upload-pack" | "git-receive-pack")
    )
}

fn asset(name: &str) -> Option<&'static [u8]> {
    let index = ASSETS.binary_search_by_key(&name, |(name, _)| *name).ok()?;
    Some(ASSETS[index].1)
}

fn serve(name: &str, content: &'static [u8], method: Method) -> Response {
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mime = match name.rsplit_once('.').map(|(_, suffix)| suffix) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("webp") => "image/webp",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("json" | "map") => "application/json",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(Bytes::from_static(content))
    };
    (
        [
            (header::CACHE_CONTROL, cache),
            (header::CONTENT_TYPE, mime),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        [(header::CONTENT_LENGTH, content.len().to_string())],
        body,
    )
        .into_response()
}
