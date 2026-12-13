use std::{future::Future, io, time::Duration};

use async_compression::tokio::bufread::GzipDecoder;
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_git::{GitProcess, ReadRepository};
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::ChildStdout,
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use tokio_util::io::StreamReader;

#[derive(Clone, Copy)]
pub(super) enum Service {
    Upload,
    Receive,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Upload => "git-upload-pack",
            Self::Receive => "git-receive-pack",
        }
    }

    fn request_type(self) -> &'static str {
        match self {
            Self::Upload => "application/x-git-upload-pack-request",
            Self::Receive => "application/x-git-receive-pack-request",
        }
    }

    fn result_type(self) -> &'static str {
        match self {
            Self::Upload => "application/x-git-upload-pack-result",
            Self::Receive => "application/x-git-receive-pack-result",
        }
    }

    fn advertisement_type(self) -> &'static str {
        match self {
            Self::Upload => "application/x-git-upload-pack-advertisement",
            Self::Receive => "application/x-git-receive-pack-advertisement",
        }
    }
}

pub(super) async fn advertisement(repo: &ReadRepository, service: Service) -> Response {
    let result = match service {
        Service::Upload => repo.advertise_upload_pack(None),
        Service::Receive => repo.advertise_receive_pack(),
    };
    let process = match result {
        Ok(process) => process,
        Err(error) => return git_failure(service, error),
    };
    let advertisement = match super::archives::stream_git_body(process).await {
        Ok(Some(body)) => body,
        Ok(None) => return git_failure(service, "empty Git advertisement"),
        Err(error) => return git_failure(service, error),
    };
    let preamble = format!("# service={}\n", service.name());
    let prefix = Bytes::from(format!("{:04x}{preamble}0000", preamble.len() + 4));
    let body =
        Body::from_stream(stream::iter([Ok(prefix)]).chain(advertisement.into_data_stream()));
    (
        [
            (header::CONTENT_TYPE, service.advertisement_type()),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        body,
    )
        .into_response()
}

pub(super) async fn upload_pack(repo: &ReadRepository, request: Request) -> Response {
    // Use Git wire protocol v0 for upload-pack object-store semantics.
    rpc(
        Service::Upload,
        request,
        repo.spawn_upload_pack(None, forged_git::PackTransport::Http),
    )
    .await
}

pub(super) async fn rpc(
    service: Service,
    request: Request,
    start: impl Future<Output = anyhow::Result<GitProcess>>,
) -> Response {
    let (parts, body) = request.into_parts();
    let gzip = match request_encoding(service, &parts.headers) {
        Ok(gzip) => gzip,
        Err(response) => return response,
    };
    let mut process = match start.await {
        Ok(process) => process,
        Err(error) => return git_failure(service, error),
    };
    let (Some(mut stdin), Some(stdout)) = (process.take_stdin(), process.take_stdout()) else {
        return git_failure(service, "Git RPC pipes unavailable");
    };
    let writer = RequestWriter(tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs(60);
        timeout_at(deadline, async {
            let body = body.into_data_stream().map_err(io::Error::other);
            let mut data = StreamReader::new(Box::pin(body));
            if gzip {
                let mut decoder = GzipDecoder::new(data);
                decoder.multiple_members(true);
                tokio::io::copy(&mut decoder, &mut stdin).await?;
            } else {
                tokio::io::copy(&mut data, &mut stdin).await?;
            }
            stdin.shutdown().await
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Git request body timeout"))?
    }));
    let state = Rpc {
        service,
        process,
        stdout,
        writer: Some(writer),
    };
    let mut chunks = Box::pin(stream::try_unfold(state, Rpc::read));
    let body = match chunks.try_next().await {
        Ok(Some(first)) => Body::from_stream(stream::iter([Ok(first)]).chain(chunks)),
        Ok(None) => Body::empty(),
        Err(error) => return git_failure(service, error),
    };
    (
        [
            (header::CONTENT_TYPE, service.result_type()),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        body,
    )
        .into_response()
}

fn request_encoding(service: Service, headers: &HeaderMap) -> Result<bool, Response> {
    let gzip = match headers.get(header::CONTENT_ENCODING).map(|v| v.as_bytes()) {
        None => false,
        Some(value) if value.eq_ignore_ascii_case(b"identity") => false,
        Some(value) if value.eq_ignore_ascii_case(b"gzip") => true,
        _ => {
            return Err(super::git_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported content encoding",
            ));
        }
    };
    let correct_type = match headers.get(header::CONTENT_TYPE) {
        Some(value) => value == service.request_type(),
        None => matches!(service, Service::Upload),
    };
    if !correct_type {
        return Err(super::git_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid Git RPC content type",
        ));
    }
    Ok(gzip)
}

struct Rpc {
    service: Service,
    process: GitProcess,
    stdout: ChildStdout,
    writer: Option<RequestWriter>,
}

impl Rpc {
    async fn read(mut self) -> io::Result<Option<(Bytes, Self)>> {
        let mut chunk = Vec::with_capacity(32 * 1024);
        let n = loop {
            if let Some(writer) = &mut self.writer {
                tokio::select! {
                    result = &mut writer.0 => {
                        self.writer = None;
                        // A successful Git response may close its input once
                        // the final command has been read.
                        match result.map_err(io::Error::other)? {
                            Ok(()) => (),
                            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => (),
                            Err(error) => return Err(error),
                        }
                    }
                    result = self.stdout.read_buf(&mut chunk) => break result?,
                }
            } else {
                break self.stdout.read_buf(&mut chunk).await?;
            }
        };
        if n > 0 {
            return Ok(Some((Bytes::from(chunk), self)));
        }
        let status = self.process.wait().await?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "{} exited with {status}",
                self.service.name()
            )));
        }
        Ok(None)
    }
}

struct RequestWriter(JoinHandle<io::Result<()>>);

impl Drop for RequestWriter {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn git_failure(service: Service, error: impl std::fmt::Display) -> Response {
    eprintln!("{} failed: {error}", service.name());
    match service {
        Service::Upload => {
            super::git_error(StatusCode::INTERNAL_SERVER_ERROR, "git upload-pack failed")
        }
        Service::Receive => super::git_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "git receive-pack unavailable",
        ),
    }
}
