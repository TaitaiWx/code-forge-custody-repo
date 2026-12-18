use std::io::SeekFrom;

use anyhow::{Context, Result};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_objectstore::ObjectRange;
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
    let range = match requested_range(method, headers, total, None) {
        Ok(range) => range,
        Err(response) => return Ok(response),
    };
    if let Some(range) = range {
        file.seek(SeekFrom::Start(range.start()))
            .await
            .context("seek download file")?;
    }
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(reader_stream(
            file,
            range.map_or(total, ObjectRange::content_length),
        ))
    };
    Ok(private_response(download_response(
        body,
        content_type,
        total,
        range,
    )))
}

pub(super) fn requested_range(
    method: &Method,
    headers: &HeaderMap,
    total: u64,
    etag: Option<&str>,
) -> Result<Option<ObjectRange>, Response> {
    let Some(value) = headers.get(header::RANGE) else {
        return Ok(None);
    };
    if *method != Method::GET
        || headers
            .get(header::IF_RANGE)
            .is_some_and(|v| etag.is_none_or(|tag| v != tag))
    {
        return Ok(None);
    }
    match value.to_str().ok().and_then(|s| parse_range(s, total)) {
        Some(range) => Ok(Some(range)),
        None => Err(private_response(
            (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
                Body::empty(),
            )
                .into_response(),
        )),
    }
}

pub(super) fn download_response(
    body: Body,
    content_type: &'static str,
    total: u64,
    range: Option<ObjectRange>,
) -> Response {
    let len = range.map_or(total, ObjectRange::content_length);
    let mut response = (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CONTENT_LENGTH, HeaderValue::from(len)),
            (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
        ],
        body,
    )
        .into_response();
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            range.content_range().parse().expect("numeric byte range"),
        );
    }
    response
}

fn parse_range(value: &str, len: u64) -> Option<ObjectRange> {
    let last = len.checked_sub(1)?;
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().ok()?;
        return ObjectRange::new(len.saturating_sub(suffix), last, len);
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<u64>().ok()?.min(last)
    };
    ObjectRange::new(start, end, len)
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

#[test]
fn lfs_ranges_cover_large_offsets_validators_and_invalid_requests() {
    let total = 5_u64 << 30;
    let etag = Some("\"abc\"");
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=4294967296-"));
    headers.insert(header::IF_RANGE, HeaderValue::from_static("\"abc\""));
    let range = requested_range(&Method::GET, &headers, total, etag).unwrap();
    let response = download_response(Body::empty(), "application/octet-stream", total, range);
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "1073741824");
    assert_eq!(
        response.headers()[header::CONTENT_RANGE],
        "bytes 4294967296-5368709119/5368709120"
    );
    assert_eq!(
        requested_range(&Method::HEAD, &headers, total, etag).unwrap(),
        None
    );
    assert_eq!(
        requested_range(&Method::GET, &headers, total, Some("\"old\"")).unwrap(),
        None
    );
    headers.remove(header::IF_RANGE);
    for value in ["bytes=-8", "bytes=8-200", "bytes=8-15"] {
        headers.insert(header::RANGE, HeaderValue::from_static(value));
        assert_eq!(
            requested_range(&Method::GET, &headers, 16, etag).unwrap(),
            ObjectRange::new(8, 15, 16)
        );
    }
    for value in ["bytes=16-", "bytes=-0", "bytes=8-4", "bytes=1-2,4-6"] {
        headers.insert(header::RANGE, HeaderValue::from_static(value));
        let response = requested_range(&Method::GET, &headers, 16, etag).unwrap_err();
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */16");
    }
    assert!(parse_range("bytes=0-", 0).is_none());
}
