use std::io::SeekFrom;

use anyhow::{Context, Result};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};
use tokio_util::io::ReaderStream;

use super::private_response;

pub(super) fn reader_stream<R: tokio::io::AsyncRead>(
    reader: R,
    len: u64,
) -> ReaderStream<tokio::io::Take<R>> {
    let capacity = len.clamp(1, 64 * 1024) as usize;
    ReaderStream::with_capacity(reader.take(len), capacity)
}

pub(super) async fn stream(
    mut file: File,
    total: u64,
    method: &Method,
    headers: &HeaderMap,
    content_type: &'static str,
) -> Result<Response> {
    let range = if *method == Method::GET {
        headers.get(header::RANGE).map(|range| {
            range
                .to_str()
                .ok()
                .and_then(|range| parse_range(range, total))
        })
    } else {
        None
    };
    let (status, start, len, content_range) = match range {
        Some(Some((start, end))) => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{total}")),
        ),
        Some(None) => {
            return Ok(private_response(
                (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{total}"))],
                    Body::empty(),
                )
                    .into_response(),
            ));
        }
        None => (StatusCode::OK, 0, total, None),
    };
    if start != 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .context("seek download file")?;
    }
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(reader_stream(file, len))
    };
    let mut response = private_response(
        (
            status,
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                (header::CONTENT_LENGTH, HeaderValue::from(len)),
                (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
            ],
            body,
        )
            .into_response(),
    );
    if let Some(range) = content_range {
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            range.parse().expect("numeric byte range"),
        );
    }
    Ok(response)
}

fn parse_range(value: &str, len: u64) -> Option<(u64, u64)> {
    let last = len.checked_sub(1)?;
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().ok()?;
        return (suffix != 0).then_some((len.saturating_sub(suffix), last));
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<u64>().ok()?.min(last)
    };
    (start <= end).then_some((start, end))
}

#[tokio::test]
async fn download_is_bounded_and_stops_at_the_recorded_size() {
    use futures_util::StreamExt;
    let mut stream = reader_stream(tokio::io::repeat(9), 1024 * 1024 + 7);
    let mut lengths = Vec::new();
    while let Some(chunk) = stream.next().await {
        lengths.push(chunk.unwrap().len());
    }
    assert_eq!(lengths.iter().sum::<usize>(), 1024 * 1024 + 7);
    assert!(lengths.len() <= 17);
    assert!(lengths.iter().all(|&size| size <= 64 * 1024));
}
