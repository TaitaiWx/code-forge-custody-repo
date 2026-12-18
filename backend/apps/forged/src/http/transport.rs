mod spool;
use std::{
    future::Future,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

static MEMORY_RESPONSES: AtomicU64 = AtomicU64::new(0);
static DISK_RESPONSES: AtomicU64 = AtomicU64::new(0);
static DISK_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static STREAM_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static SPOOL_READ_BYTES: AtomicU64 = AtomicU64::new(0);
static SPOOL_REUSED_BYTES: AtomicU64 = AtomicU64::new(0);
static SPOOL_CHUNKS: AtomicU64 = AtomicU64::new(0);
static SPOOL_BATCHES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pack_metrics() -> [u64; 8] {
    [
        &MEMORY_RESPONSES,
        &DISK_RESPONSES,
        &DISK_FALLBACKS,
        &STREAM_TIMEOUTS,
        &SPOOL_READ_BYTES,
        &SPOOL_REUSED_BYTES,
        &SPOOL_CHUNKS,
        &SPOOL_BATCHES,
    ]
    .map(|n| n.load(Ordering::Relaxed))
}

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
        Service::Upload => repo.advertise_upload_pack(None).await,
        Service::Receive => repo.advertise_receive_pack().await,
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

enum Delivery {
    Disk(Arc<spool::Pack>),
    Stream,
    Shared { blocks: Vec<Bytes>, len: u64 },
    Busy,
}

#[derive(Default)]
pub(super) struct UploadBatch {
    delivery: tokio::sync::OnceCell<Delivery>,
    joined: tokio::sync::Notify,
}

pub(super) type Uploads = forged_concurrency::Batches<(i64, Bytes), UploadBatch>;
const MAX_SHARED: usize = 16 << 20;
const BLOCK: usize = 128 << 10;
const PACK_BLOCKS: usize = MAX_SHARED / BLOCK;
static PACK_BUFFERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4 * PACK_BLOCKS);

impl UploadBatch {
    fn join(groups: &Uploads, key: (i64, Bytes)) -> Arc<Self> {
        let batch = groups.join(key);
        if Arc::strong_count(&batch) > 1 {
            batch.joined.notify_one();
        }
        batch
    }
}

struct SharedPack {
    data: Vec<u8>,
    _permit: tokio::sync::SemaphorePermit<'static>,
}

impl AsRef<[u8]> for SharedPack {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

async fn upload(repo: &ReadRepository, request: Request) -> Response {
    rpc(
        Service::Upload,
        request,
        repo.spawn_upload_pack(None, forged_git::PackTransport::Http),
    )
    .await
}

async fn reserve_buffer<'a>(
    slots: &'a tokio::sync::Semaphore,
    batch: &Arc<UploadBatch>,
    deadline: Instant,
) -> Result<Option<tokio::sync::SemaphorePermit<'a>>, ()> {
    let start = Instant::now();
    tokio::time::sleep_until(deadline.min(start + Duration::from_millis(12))).await;
    if slots.available_permits() < PACK_BLOCKS && Arc::strong_count(batch) == 1 {
        let until = deadline.min(start + Duration::from_millis(250));
        let _ = timeout_at(until, batch.joined.notified()).await;
    }
    if Arc::strong_count(batch) == 1 {
        return Ok(None);
    }
    let permit = timeout_at(deadline, slots.acquire_many(PACK_BLOCKS as u32))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    Ok(Some(permit))
}

pub(super) async fn upload_pack(
    state: &super::RepositoryState,
    repo: &ReadRepository,
    request: Request,
    actor: Option<i64>,
) -> Response {
    use http_body::Body as _;
    if !matches!(request.body().size_hint().exact(), Some(1..=4096))
        || !matches!(
            request_encoding(Service::Upload, request.headers()),
            Ok(false)
        )
    {
        return upload(repo, request).await;
    }
    let (_, body) = request.into_parts();
    let Ok(Ok(data)) =
        tokio::time::timeout(Duration::from_secs(60), axum::body::to_bytes(body, 4096)).await
    else {
        return super::git_error(StatusCode::BAD_REQUEST, "invalid Git request body");
    };
    let key = (repo.repository_id(), data);
    let request = || Request::new(Body::from(key.1.clone()));
    if !key.1.ends_with(b"0009done\n") || key.1.get(4..9) != Some(b"want ") {
        return upload(repo, request()).await;
    }
    let wait = match forged_git::pack_queue_wait() {
        Ok(wait) => wait,
        Err(error) => return git_failure(Service::Upload, error),
    };
    let deadline = Instant::now() + wait;
    let groups = &state.uploads_in_flight;
    let batch = UploadBatch::join(groups, key.clone());
    let mut original = None;
    let shared = batch
        .delivery
        .get_or_init(|| async {
            let permit = reserve_buffer(&PACK_BUFFERS, &batch, deadline).await;
            groups.seal(&key, &batch);
            let permit = match permit {
                Ok(Some(permit)) => permit,
                Ok(None) => return Delivery::Stream,
                Err(()) => return Delivery::Busy,
            };
            let start = repo.spawn_upload_pack(None, forged_git::PackTransport::Http);
            let Ok(process) = timeout_at(deadline, start).await else {
                return Delivery::Busy;
            };
            let response = rpc(Service::Upload, request(), std::future::ready(process)).await;
            if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                return Delivery::Busy;
            }
            match share_pack(response, permit).await {
                Ok(blocks) => Delivery::Shared {
                    len: blocks.iter().map(|block| block.len() as u64).sum(),
                    blocks,
                },
                Err(response) => match spool::store(response, &state.pack_spool).await {
                    Ok(pack) => Delivery::Disk(pack),
                    Err(response) => {
                        if response.status().is_success() {
                            DISK_FALLBACKS.fetch_add(1, Ordering::Relaxed);
                        }
                        original = Some(response);
                        Delivery::Stream
                    }
                },
            }
        })
        .await;
    match shared {
        Delivery::Busy => pack_busy(),
        Delivery::Stream => match original {
            Some(response) => response,
            None => upload(repo, request()).await,
        },
        Delivery::Disk(pack) => {
            shared_response(pack.len, actor, deadline, &DISK_RESPONSES, || pack.body()).await
        }
        Delivery::Shared { blocks, len } => {
            shared_response(*len, actor, deadline, &MEMORY_RESPONSES, || {
                Body::from_stream(stream::iter(
                    blocks.clone().into_iter().map(Ok::<_, io::Error>),
                ))
            })
            .await
        }
    }
}

async fn shared_response(
    length: u64,
    actor: Option<i64>,
    deadline: Instant,
    counter: &AtomicU64,
    body: impl FnOnce() -> Body,
) -> Response {
    let body = if length > BLOCK as u64 {
        if let Some(id) = actor {
            forged_concurrency::CiTiming::capture().record("clone_shared", id);
        }
        match forged_git::shared_pack_slot(deadline).await {
            Ok(slot) => limited_body(body(), slot),
            Err(error) if error.is::<forged_git::PackQueueFull>() => {
                STREAM_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                return pack_busy();
            }
            Err(error) => return git_failure(Service::Upload, error),
        }
    } else {
        body()
    };
    counter.fetch_add(1, Ordering::Relaxed);
    let mut response = rpc_response(Service::Upload, body);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, length.into());
    response
}

fn limited_body(body: Body, slot: tokio::sync::SemaphorePermit<'static>) -> Body {
    Body::from_stream(stream::unfold(
        (body.into_data_stream(), slot),
        |(mut stream, slot)| async move {
            let chunk = stream.next().await?;
            if let Ok(bytes) = &chunk {
                forged_git::record_shared_pack_bytes(bytes.len());
            }
            Some((chunk, (stream, slot)))
        },
    ))
}

pub(super) fn pack_busy() -> Response {
    let mut response = super::git_error(StatusCode::SERVICE_UNAVAILABLE, "Git pack queue full");
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("2"));
    response
}

async fn share_pack(
    response: Response,
    mut permit: tokio::sync::SemaphorePermit<'static>,
) -> Result<Vec<Bytes>, Response> {
    if response.status() != StatusCode::OK {
        return Err(response);
    }
    let (parts, body) = response.into_parts();
    let mut stream = body.into_data_stream();
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    let mut remaining = permit.num_permits() * BLOCK;
    let mut flush = |blocks: &mut Vec<Bytes>, data: &mut Vec<u8>| {
        if !data.is_empty() {
            blocks.push(Bytes::from_owner(SharedPack {
                data: std::mem::take(data),
                _permit: permit.split(1).expect("reserved Git pack block"),
            }));
        }
    };
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) if bytes.len() <= remaining => {
                remaining -= bytes.len();
                let mut rest = &bytes[..];
                while !rest.is_empty() {
                    if current.is_empty() {
                        current.reserve_exact(BLOCK);
                    }
                    let (head, tail) = rest.split_at(rest.len().min(BLOCK - current.len()));
                    current.extend_from_slice(head);
                    rest = tail;
                    if current.len() == BLOCK {
                        flush(&mut blocks, &mut current);
                    }
                }
            }
            last => {
                flush(&mut blocks, &mut current);
                let prefix = stream::iter(blocks.into_iter().map(Ok).chain([last]));
                return Err(Response::from_parts(
                    parts,
                    Body::from_stream(prefix.chain(stream)),
                ));
            }
        }
    }
    flush(&mut blocks, &mut current);
    Ok(blocks)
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
        Err(error) if error.is::<forged_git::PackQueueFull>() => return pack_busy(),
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
    rpc_response(service, body)
}

fn rpc_response(service: Service, body: Body) -> Response {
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

#[tokio::test]
async fn shared_transfer_capacity_follows_response_lifetime() {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let response = || limited_body(Body::from("PACK"), SLOTS.try_acquire().unwrap());
    let before = forged_git::shared_pack_bytes();
    let mut stream = response().into_data_stream();
    assert_eq!(stream.next().await.unwrap().unwrap(), "PACK");
    assert_eq!(SLOTS.available_permits(), 0);
    drop(stream);
    let mut complete = response().into_data_stream();
    assert_eq!(complete.next().await.unwrap().unwrap(), "PACK");
    assert!(complete.next().await.is_none());
    assert!(forged_git::shared_pack_bytes() >= before + 8);
    assert_eq!(SLOTS.available_permits(), 1);
}

#[tokio::test]
async fn duplicate_clone_reuses_released_memory_within_its_budget() {
    let slots = tokio::sync::Semaphore::new(PACK_BLOCKS);
    let held = slots.try_acquire().unwrap();
    let groups = Uploads::default();
    let key = (9, Bytes::from_static(b"want"));
    let batch = UploadBatch::join(&groups, key.clone());
    let pending = reserve_buffer(&slots, &batch, Instant::now() + Duration::from_secs(5));
    tokio::pin!(pending);
    assert!(futures_util::poll!(&mut pending).is_pending());
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(futures_util::poll!(&mut pending).is_pending());
    let peer = UploadBatch::join(&groups, key);
    drop(held);
    let std::task::Poll::Ready(Ok(Some(permit))) = futures_util::poll!(&mut pending) else {
        panic!("duplicate clone was left waiting after capacity became available");
    };
    assert!(Arc::ptr_eq(&batch, &peer));
    assert_eq!(permit.num_permits(), PACK_BLOCKS);
}

#[tokio::test]
async fn contention_keeps_duplicate_clones_together_within_the_queue_budget() {
    let slots = tokio::sync::Semaphore::new(PACK_BLOCKS);
    let held = slots.try_acquire().unwrap();
    let groups = Uploads::default();
    let key = (7, Bytes::from_static(b"want"));
    let batch = groups.join(key.clone());
    let peer = groups.join(key.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    let pending = reserve_buffer(&slots, &batch, deadline);
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(320), &mut pending)
            .await
            .is_err()
    );
    assert!(Arc::ptr_eq(&peer, &groups.join(key)));
    drop(held);
    let permit = pending.await.unwrap().unwrap();
    assert!(
        reserve_buffer(&slots, &batch, Instant::now())
            .await
            .is_err()
    );
    drop(permit);
    drop(peer);
    assert!(
        reserve_buffer(&slots, &batch, deadline)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn saturated_pack_queue_advertises_a_retry() {
    use anyhow::Context;
    let request = Request::builder()
        .header(header::CONTENT_TYPE, Service::Upload.request_type())
        .body(Body::empty())
        .unwrap();
    let response = rpc(Service::Upload, request, async {
        Err(std::io::Error::from(io::ErrorKind::TimedOut)).context(forged_git::PackQueueFull)
    })
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "2");
}

#[tokio::test]
async fn shared_pack_capacity_is_held_until_the_last_reader_finishes() {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let chunks = [
        Ok::<_, io::Error>(Bytes::from_static(b"PACK")),
        Ok(Bytes::from_static(b"data")),
    ];
    let body = Body::from_stream(stream::iter(chunks));
    let pack = share_pack(
        rpc_response(Service::Upload, body),
        SLOTS.try_acquire().unwrap(),
    )
    .await
    .unwrap();
    let peer = pack.clone();
    drop(pack);
    assert_eq!(SLOTS.available_permits(), 0);
    assert_eq!(peer.concat(), b"PACKdata"[..]);
    drop(peer);
    assert_eq!(SLOTS.available_permits(), 1);
}

#[tokio::test]
async fn readers_release_consumed_blocks_and_unused_reservations() {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(PACK_BLOCKS);
    let pack = share_pack(
        rpc_response(Service::Upload, Body::from(vec![7; BLOCK + 1])),
        SLOTS.try_acquire_many(PACK_BLOCKS as u32).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(SLOTS.available_permits(), PACK_BLOCKS - 2);
    let slow = pack[1].clone();
    drop(pack);
    assert_eq!(SLOTS.available_permits(), PACK_BLOCKS - 1);
    assert_eq!(slow.as_ref(), &[7]);
    drop(slow);
    assert_eq!(SLOTS.available_permits(), PACK_BLOCKS);
}

#[tokio::test]
async fn large_pack_falls_back_to_streaming_without_dropping_prefix_or_tail() {
    let chunks = [
        Ok::<_, io::Error>(Bytes::from(vec![1; MAX_SHARED])),
        Ok(Bytes::from_static(b"end")),
        Ok(Bytes::from_static(b"tail")),
    ];
    let body = Body::from_stream(stream::iter(chunks));
    let reply = share_pack(
        rpc_response(Service::Upload, body),
        PACK_BUFFERS.try_acquire_many(PACK_BLOCKS as u32).unwrap(),
    )
    .await
    .unwrap_err();
    let mut stream = reply.into_body().into_data_stream();
    let mut received = 0;
    while received < MAX_SHARED {
        let data = stream.try_next().await.unwrap().unwrap();
        assert!(data.iter().all(|&b| b == 1));
        received += data.len();
    }
    assert_eq!(received, MAX_SHARED);
    assert_eq!(stream.try_next().await.unwrap().unwrap(), b"end"[..]);
    assert_eq!(stream.try_next().await.unwrap().unwrap(), b"tail"[..]);
    assert!(stream.try_next().await.unwrap().is_none());
}
