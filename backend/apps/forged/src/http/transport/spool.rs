use std::{
    fs::File,
    io::{self, IoSlice, Write},
    os::unix::fs::FileExt,
    sync::{Arc, atomic::Ordering},
};

use axum::{
    body::{Body, Bytes},
    http::StatusCode,
    response::Response,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::{
    sync::{OnceCell, OwnedSemaphorePermit, Semaphore},
    task::spawn_blocking,
};

const MIB: usize = 1 << 20;
const WRITE_SLICES: usize = 32;

pub(super) struct Pack {
    file: Arc<File>,
    pub(super) len: u64,
    reservation: OwnedSemaphorePermit,
    blocks: forged_concurrency::Batches<u64, OnceCell<Vec<u8>>>,
}

struct Block(Arc<OnceCell<Vec<u8>>>);

impl AsRef<[u8]> for Block {
    fn as_ref(&self) -> &[u8] {
        self.0.get().expect("initialized Git pack block")
    }
}

impl Pack {
    pub(super) fn body(self: &Arc<Self>) -> Body {
        Body::from_stream(stream::try_unfold(
            (Arc::clone(self), 0u64),
            |(pack, offset)| async move {
                let size = (pack.len - offset).min(super::BLOCK as u64) as usize;
                if size == 0 {
                    return Ok::<_, io::Error>(None);
                }
                let block = pack.blocks.join(offset);
                let mut counter = &super::SPOOL_REUSED_BYTES;
                block
                    .get_or_try_init(|| async {
                        counter = &super::SPOOL_READ_BYTES;
                        let reader = Arc::clone(&pack);
                        spawn_blocking(move || {
                            let mut data = vec![0; size];
                            reader.file.read_exact_at(&mut data, offset)?;
                            Ok::<_, io::Error>(data)
                        })
                        .await?
                    })
                    .await?;
                counter.fetch_add(size as u64, std::sync::atomic::Ordering::Relaxed);
                let data = Bytes::from_owner(Block(block));
                Ok(Some((data, (pack, offset + size as u64))))
            },
        ))
    }

    async fn append(&mut self, chunks: &[Bytes]) -> bool {
        let end = self.len + chunks.iter().map(|chunk| chunk.len() as u64).sum::<u64>();
        if !super::super::repository::extend_spool(&mut self.reservation, end) {
            return false;
        }
        let file = Arc::clone(&self.file);
        let pending = chunks.to_vec();
        if !matches!(
            spawn_blocking(move || write_batch(file.as_ref(), &pending)).await,
            Ok(Ok(()))
        ) {
            return false;
        }
        super::SPOOL_CHUNKS.fetch_add(chunks.len() as u64, Ordering::Relaxed);
        super::SPOOL_BATCHES.fetch_add(1, Ordering::Relaxed);
        self.len = end;
        true
    }
}

fn write_batch(mut output: impl Write, chunks: &[Bytes]) -> io::Result<()> {
    let mut buffers = [IoSlice::new(&[]); WRITE_SLICES];
    let mut pending = &mut buffers[..chunks.len()];
    for (buffer, chunk) in pending.iter_mut().zip(chunks) {
        *buffer = IoSlice::new(chunk);
    }
    while !pending.is_empty() {
        match output.write_vectored(pending) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => IoSlice::advance_slices(&mut pending, n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) async fn store(
    response: Response,
    quota: &Arc<Semaphore>,
) -> Result<Arc<Pack>, Response> {
    if response.status() != StatusCode::OK {
        return Err(response);
    }
    let Ok(reservation) = quota
        .clone()
        .try_acquire_many_owned((super::MAX_SHARED / MIB + 1) as u32)
    else {
        return Err(response);
    };
    let Ok(Ok(file)) = spawn_blocking(tempfile::tempfile).await else {
        return Err(response);
    };
    let mut pack = Pack {
        file: Arc::new(file),
        len: 0,
        reservation,
        blocks: Default::default(),
    };
    let (parts, body) = response.into_parts();
    let mut input = body.into_data_stream().map_err(io::Error::other).fuse();
    let mut pending = Vec::with_capacity(WRITE_SLICES);
    loop {
        let mut bytes = 0;
        let mut error = None;
        while bytes < MIB && pending.len() < WRITE_SLICES {
            match input.next().await {
                Some(Ok(chunk)) if chunk.is_empty() => continue,
                Some(Ok(chunk)) => {
                    bytes += chunk.len();
                    pending.push(chunk);
                }
                Some(Err(cause)) => {
                    error = Some(Err(cause));
                    break;
                }
                None if pending.is_empty() => return Ok(Arc::new(pack)),
                None => break,
            }
        }
        if error.is_none() && pack.append(&pending).await {
            pending.clear();
            continue;
        }
        let stored = Arc::new(pack)
            .body()
            .into_data_stream()
            .map_err(io::Error::other);
        let rest = stream::iter(pending.into_iter().map(Ok).chain(error)).chain(input);
        return Err(Response::from_parts(
            parts,
            Body::from_stream(stored.chain(rest)),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn transfer() -> Response {
        let blocks = (0..19u8).map(|n| Ok::<_, io::Error>(Bytes::from(vec![n; MIB])));
        Response::new(Body::from_stream(stream::iter(blocks)))
    }

    async fn verify(body: Body) {
        let bytes = to_bytes(body, 19 * MIB).await.unwrap();
        assert_eq!(bytes.len(), 19 * MIB);
        for (n, block) in bytes.chunks_exact(MIB).enumerate() {
            assert!(block.iter().all(|&value| value == n as u8));
        }
    }

    #[test]
    fn partial_vectored_write_reports_exhaustion() {
        let mut target = [0; 6];
        let parts = [Bytes::from_static(b"PACK"), Bytes::from_static(b"data")];
        let error = write_batch(&mut target[..], &parts).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        assert_eq!(&target, b"PACKda");
    }

    #[tokio::test]
    async fn fragmented_input_preserves_order_and_terminal_errors() {
        let quota = Arc::new(Semaphore::new(17));
        let count = 2 * WRITE_SLICES + 3;
        let expected = (0..count as u8).collect::<Vec<_>>();
        for fail in [false, true] {
            let chunks = expected
                .iter()
                .map(|&byte| Ok(Bytes::from(vec![byte])))
                .collect::<Vec<_>>();
            let end = fail.then(|| Err(io::Error::other("incomplete Git pack")));
            let input = Body::from_stream(stream::iter(chunks.into_iter().chain(end)));
            let body = match store(Response::new(input), &quota).await {
                Ok(pack) => {
                    assert!(!fail);
                    assert_eq!(pack.len, count as u64);
                    pack.body()
                }
                Err(response) => {
                    assert!(fail);
                    response.into_body()
                }
            };
            let mut data = Vec::new();
            let mut stream = body.into_data_stream();
            let result = loop {
                match stream.try_next().await {
                    Ok(Some(chunk)) => data.extend_from_slice(&chunk),
                    result => break result,
                }
            };
            assert_eq!(result.is_err(), fail);
            assert_eq!(data, expected);
            drop(stream);
            assert_eq!(quota.available_permits(), 17);
        }
    }

    #[tokio::test]
    async fn each_reader_has_a_cursor_and_holds_the_budget() {
        let quota = Arc::new(Semaphore::new(20));
        let pack = store(transfer(), &quota).await.unwrap();
        let first = pack.body();
        let second = pack.body();
        let slow = pack.body();
        drop(pack);
        tokio::join!(verify(first), verify(second));
        assert_eq!(quota.available_permits(), 1);
        drop(slow);
        assert_eq!(quota.available_permits(), 20);
    }

    #[tokio::test]
    async fn concurrent_readers_share_only_live_blocks_at_the_same_offset() {
        let quota = Arc::new(Semaphore::new(20));
        let pack = store(transfer(), &quota).await.unwrap();
        let mut first = pack.body().into_data_stream();
        let mut second = pack.body().into_data_stream();
        let (a, b) = tokio::join!(first.try_next(), second.try_next());
        let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());
        assert_eq!(a.as_ptr(), b.as_ptr());
        let next = first.try_next().await.unwrap().unwrap();
        assert_ne!(a.as_ptr(), next.as_ptr());
        let active = Arc::downgrade(&pack.blocks.join(0));
        drop(a);
        assert!(active.upgrade().is_some());
        drop(b);
        assert!(active.upgrade().is_none());
        assert_eq!(
            second.try_next().await.unwrap().unwrap().as_ptr(),
            next.as_ptr()
        );
    }

    #[tokio::test]
    async fn budget_exhaustion_replays_the_prefix_once() {
        for size in [0, 17, 18] {
            let quota = Arc::new(Semaphore::new(size));
            let Err(response) = store(transfer(), &quota).await else {
                panic!("pack exceeded its disk budget");
            };
            verify(response.into_body()).await;
            assert_eq!(quota.available_permits(), size);
        }
    }
}
