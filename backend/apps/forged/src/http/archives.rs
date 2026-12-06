use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::http::{
    HeaderValue, Method, StatusCode,
    header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE},
};
use axum::response::{IntoResponse, Response};
use forged_git::{ArchiveFormat, GitProcess, ReadRepository};
use futures_util::{StreamExt, TryStreamExt, stream};
use std::io;
use tokio::io::AsyncReadExt;

pub(super) struct ArchiveRequest {
    reference: String,
    format: ArchiveFormat,
}

impl ArchiveRequest {
    pub(super) fn parse(kind: &str, raw_spec: &str) -> Option<Result<Self, Response>> {
        let (reference, format) = match kind {
            "archive" => {
                let Some(spec) = [
                    (".tar.gz", ArchiveFormat::TarGz),
                    (".tgz", ArchiveFormat::TarGz),
                    (".zip", ArchiveFormat::Zip),
                ]
                .into_iter()
                .find_map(|(suffix, format)| raw_spec.strip_suffix(suffix).map(|r| (r, format))) else {
                    return Some(Err((
                        StatusCode::BAD_REQUEST,
                        "expected <ref>.tar.gz or <ref>.zip\n",
                    )
                        .into_response()));
                };
                spec
            }
            "tar.gz" | "tarball" => (raw_spec, ArchiveFormat::TarGz),
            "zipball" => (raw_spec, ArchiveFormat::Zip),
            _ => return None,
        };
        if reference.is_empty() && kind != "archive" {
            return Some(Err(
                (StatusCode::BAD_REQUEST, "missing ref\n").into_response()
            ));
        }
        Some(Ok(Self {
            reference: reference.to_owned(),
            format,
        }))
    }
}

pub(super) async fn serve(
    repo: &ReadRepository,
    name: &str,
    method: &Method,
    request: ArchiveRequest,
) -> Response {
    let reference = if request.reference.is_empty() {
        "HEAD"
    } else {
        &request.reference
    };
    let commit = match repo.resolve_commit(reference).await {
        Ok(Some(commit)) => commit,
        Ok(None) => return (StatusCode::NOT_FOUND, "ref not found\n").into_response(),
        Err(error) => return archive_failed(error),
    };

    let (extension, mime) = match request.format {
        ArchiveFormat::TarGz => ("tar.gz", "application/gzip"),
        ArchiveFormat::Zip => ("zip", "application/zip"),
    };
    let filename = format!(
        "attachment; filename=\"{}-{}.{extension}\"",
        filename_component(name),
        filename_component(&request.reference),
    );
    let disposition = match HeaderValue::from_bytes(filename.as_bytes()) {
        Ok(value) => value,
        Err(error) => return archive_failed(error),
    };

    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        match archive_body(repo, &commit, request.format).await {
            Ok(body) => body,
            Err(error) => return archive_failed(error),
        }
    };
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(mime)),
            (CONTENT_DISPOSITION, disposition),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-cache")),
        ],
        body,
    )
        .into_response()
}

async fn archive_body(repo: &ReadRepository, commit: &str, format: ArchiveFormat) -> Result<Body> {
    stream_git_body(repo.spawn_archive(commit, format)?)
        .await?
        .context("git archive produced no output")
}

pub(super) async fn stream_git_body(mut child: GitProcess) -> Result<Option<Body>> {
    let stdout = child
        .take_stdout()
        .context("Git read process stdout unavailable")?;
    let chunks = stream::try_unfold((child, stdout), |(mut child, mut stdout)| async move {
        let mut chunk = Vec::with_capacity(32 * 1024);
        if stdout.read_buf(&mut chunk).await? != 0 {
            return Ok(Some((Bytes::from(chunk), (child, stdout))));
        }
        let status = child.wait().await?;
        if status.success() {
            Ok(None)
        } else {
            Err(io::Error::other(format!(
                "Git read process exited with {status}"
            )))
        }
    });
    let mut chunks = Box::pin(chunks);
    // Wait for the first bytes before sending download headers. From that
    // point onward, a failed exit ends the response with a body error.
    Ok(chunks
        .try_next()
        .await?
        .map(|first| Body::from_stream(stream::iter([Ok(first)]).chain(chunks))))
}

fn filename_component(value: &str) -> String {
    value
        .chars()
        .filter_map(|character| match character {
            '/' | '\\' => Some('-'),
            '"' => None,
            character if character.is_control() => None,
            character => Some(character),
        })
        .collect()
}

fn archive_failed(error: impl std::fmt::Display) -> Response {
    eprintln!("could not generate source archive: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not generate archive\n",
    )
        .into_response()
}
