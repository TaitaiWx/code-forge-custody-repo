use std::{
    io,
    num::NonZeroUsize,
    ops::Range,
    os::unix::fs::FileExt,
    sync::{Arc, LazyLock},
};

use anyhow::{Result, ensure};
use lru::LruCache;
use tokio::{
    fs::File,
    io::{AsyncWriteExt, BufWriter},
    sync::Mutex,
};

use super::Listing;

const STRIDE: u64 = 64;
const MAX_BYTES: u64 = 64 << 20;
type Slot = Arc<Mutex<Option<Arc<Index>>>>;
type Cache = LruCache<(i64, String), Slot>;

pub(super) fn slot((repo, tree): (i64, &str)) -> Slot {
    static CACHE: LazyLock<std::sync::Mutex<Cache>> =
        LazyLock::new(|| std::sync::Mutex::new(Cache::new(NonZeroUsize::new(8).unwrap())));
    CACHE
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get_or_insert((repo, tree.to_owned()), Slot::default)
        .clone()
}

#[derive(Default)]
pub(super) struct Builder {
    file: Option<BufWriter<File>>,
    buffer: Vec<u8>,
    offsets: Vec<u64>,
    focus: Option<Vec<u8>>,
    bytes: u64,
}

impl Builder {
    pub(super) async fn append(
        &mut self,
        number: u64,
        record: &[u8],
        focus: bool,
    ) -> io::Result<()> {
        if number.is_multiple_of(STRIDE) {
            self.offsets.push(self.bytes);
        }
        self.bytes += record.len() as u64 + 1;
        if self.bytes > MAX_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if focus {
            self.focus = Some(record.to_vec());
        }
        if self.bytes > 64 * 1024 && self.file.is_none() {
            let file = tokio::task::spawn_blocking(tempfile::tempfile).await??;
            let mut writer = BufWriter::with_capacity(128 * 1024, File::from_std(file));
            writer.write_all(&self.buffer).await?;
            self.buffer = Vec::new();
            self.file = Some(writer);
        }
        if let Some(writer) = &mut self.file {
            writer.write_all(record).await?;
            writer.write_u8(0).await?;
        } else {
            self.buffer.extend_from_slice(record);
            self.buffer.push(0);
        }
        Ok(())
    }

    pub(super) async fn finish(mut self, total: u64) -> io::Result<Index> {
        self.offsets.push(self.bytes);
        let file = if let Some(mut writer) = self.file {
            writer.flush().await?;
            Some(Arc::new(writer.into_inner().into_std().await))
        } else {
            None
        };
        Ok(Index {
            file,
            buffer: self.buffer,
            offsets: self.offsets,
            focus: self.focus,
            total,
        })
    }
}

pub(super) struct Index {
    file: Option<Arc<std::fs::File>>,
    buffer: Vec<u8>,
    offsets: Vec<u64>,
    focus: Option<Vec<u8>>,
    total: u64,
}

impl Index {
    pub(super) async fn page<T>(
        &self,
        range: Range<u64>,
        parse: fn(&[u8]) -> Result<T>,
    ) -> Result<Listing<T>> {
        let mut listing = Listing {
            total: self.total,
            focus: self.focus.as_deref().map(parse).transpose()?,
            items: Vec::new(),
        };
        if range.start >= self.total {
            return Ok(listing);
        }
        let start = self.offsets[(range.start / STRIDE) as usize];
        let end = self.offsets[range.end.min(self.total).div_ceil(STRIDE) as usize];
        let data;
        let bytes = if let Some(file) = &self.file {
            let file = Arc::clone(file);
            data = tokio::task::spawn_blocking(move || {
                let mut data = vec![0; (end - start) as usize];
                file.read_exact_at(&mut data, start)?;
                Ok::<_, io::Error>(data)
            })
            .await??;
            data.as_slice()
        } else {
            &self.buffer[start as usize..end as usize]
        };
        let count = (range.end.min(self.total) - range.start) as usize;
        for entry in bytes
            .split(|b| *b == 0)
            .skip((range.start % STRIDE) as usize)
            .take(count)
        {
            listing.items.push(parse(entry)?);
        }
        ensure!(listing.items.len() == count, "incomplete Git listing index");
        Ok(listing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sparse_pages_preserve_order_count_and_focus() -> Result<()> {
        for total in [0, 64, 257, 34000] {
            let mut builder = Builder::default();
            for n in 0..total {
                builder.append(n, n.to_string().as_bytes(), n == 17).await?;
            }
            let index = builder.finish(total).await?;
            assert_eq!(index.file.is_some(), total == 34000);
            for start in [0, 63, 64, 65, total.saturating_sub(100), total, total + 1] {
                let page = index
                    .page(start..start + 100, |b| {
                        Ok(std::str::from_utf8(b)?.parse::<u64>()?)
                    })
                    .await?;
                assert_eq!(page.total, total);
                assert_eq!(page.focus, (total > 17).then_some(17));
                assert!(page.items.into_iter().eq(start..total.min(start + 100)));
            }
        }
        Ok(())
    }
}
