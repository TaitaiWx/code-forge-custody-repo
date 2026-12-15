use std::{io, path::PathBuf};

use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use cap_std::{ambient_authority, fs::Dir};
use percent_encoding::percent_decode_str;

pub(crate) fn web_root() -> Option<PathBuf> {
    std::env::var_os("FORGED_WEB_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub(super) async fn fallback(uri: Uri, method: Method, headers: HeaderMap) -> Response {
    let Some(root) = web_root() else {
        return super::api_error(StatusCode::NOT_FOUND, "not found");
    };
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

    if path == "api"
        || path.starts_with("api/")
        || path.starts_with("internal/")
        || git_path(uri.path())
    {
        return super::api_error(StatusCode::NOT_FOUND, "not found");
    }
    let navigation = !path.starts_with("assets/")
        && !path.starts_with("api-docs/")
        && !headers.get(header::ACCEPT).is_some_and(|value| {
            value.to_str().is_ok_and(|value| {
                !value.split(',').any(|kind| {
                    matches!(
                        kind.split(';').next().unwrap_or_default().trim(),
                        "text/html" | "*/*" | "text/*"
                    )
                })
            })
        });
    let name = path.to_owned();
    let result = tokio::task::spawn_blocking(move || open_asset(root, &name, navigation)).await;
    let (file, len, index) = match result {
        Ok(Ok(file)) => file,
        Ok(Err(e)) if missing(&e) || e.kind() == io::ErrorKind::PermissionDenied => {
            return StatusCode::NOT_FOUND.into_response();
        }
        _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mut response = serve(
        if index { "index.html" } else { path },
        tokio::fs::File::from_std(file),
        len,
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

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn open_asset(
    root: PathBuf,
    name: &str,
    navigation: bool,
) -> io::Result<(std::fs::File, u64, bool)> {
    let dir = Dir::open_ambient_dir(root, ambient_authority())?;
    let open = |name: &str, index: bool| {
        let file = dir.open(name)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        Ok((file.into_std(), metadata.len(), index))
    };
    if !name.is_empty() && !name.split('/').any(|part| part.starts_with('.')) {
        match open(name, false) {
            Err(e) if navigation && missing(&e) => {}
            result => return result,
        }
    }
    if navigation {
        open("index.html", true)
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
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

fn serve(name: &str, file: tokio::fs::File, len: u64, method: Method) -> Response {
    let cache = if name.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mime = content_type(name);
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(super::local_download::reader_stream(file, len))
    };
    (
        [
            (header::CACHE_CONTROL, cache),
            (header::CONTENT_TYPE, mime),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        [(header::CONTENT_LENGTH, len.to_string())],
        body,
    )
        .into_response()
}

pub(super) fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, suffix)| suffix) {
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
    }
}
