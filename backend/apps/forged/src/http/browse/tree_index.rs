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
    directories: SectionBuilder,
    files: SectionBuilder,
    focus: Option<Vec<u8>>,
}

impl Builder {
    pub(super) async fn append(&mut self, record: &[u8], focus: bool) -> io::Result<()> {
        if self.directories.bytes + self.files.bytes + record.len() as u64 + 1 > MAX_BYTES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if focus {
            self.focus = Some(record.to_vec());
        }
        if super::is_blob(record) {
            self.files.append(record).await
        } else {
            self.directories.append(record).await
        }
    }

    pub(super) async fn finish(self) -> io::Result<Index> {
        Ok(Index {
            directories: self.directories.finish().await?,
            files: self.files.finish().await?,
            focus: self.focus,
        })
    }
}

pub(super) struct Index {
    directories: Section,
    files: Section,
    focus: Option<Vec<u8>>,
}

impl Index {
    pub(super) async fn page<T>(
        &self,
        range: Range<u64>,
        parse: fn(&[u8]) -> Result<T>,
    ) -> Result<Listing<T>> {
        let mut listing = Listing {
            total: self.directories.total + self.files.total,
            focus: self.focus.as_deref().map(parse).transpose()?,
            items: Vec::new(),
        };
        self.directories
            .read(range.clone(), parse, &mut listing.items)
            .await?;
        self.append_files(range, parse, &mut listing.items).await?;
        Ok(listing)
    }

    pub(super) async fn append_files<T>(
        &self,
        range: Range<u64>,
        parse: fn(&[u8]) -> Result<T>,
        items: &mut Vec<T>,
    ) -> Result<()> {
        let split = self.directories.total;
        self.files
            .read(
                range.start.saturating_sub(split)..range.end.saturating_sub(split),
                parse,
                items,
            )
            .await
    }
}

#[derive(Default)]
struct SectionBuilder {
    file: Option<BufWriter<File>>,
    buffer: Vec<u8>,
    offsets: Vec<u64>,
    bytes: u64,
    total: u64,
}

impl SectionBuilder {
    async fn append(&mut self, record: &[u8]) -> io::Result<()> {
        if self.total.is_multiple_of(STRIDE) {
            self.offsets.push(self.bytes);
        }
        self.total += 1;
        self.bytes += record.len() as u64 + 1;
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

    async fn finish(mut self) -> io::Result<Section> {
        self.offsets.push(self.bytes);
        let file = if let Some(mut writer) = self.file {
            writer.flush().await?;
            Some(Arc::new(writer.into_inner().into_std().await))
        } else {
            None
        };
        Ok(Section {
            file,
            buffer: self.buffer,
            offsets: self.offsets,
            total: self.total,
        })
    }
}

struct Section {
    file: Option<Arc<std::fs::File>>,
    buffer: Vec<u8>,
    offsets: Vec<u64>,
    total: u64,
}

impl Section {
    async fn read<T>(
        &self,
        range: Range<u64>,
        parse: fn(&[u8]) -> Result<T>,
        items: &mut Vec<T>,
    ) -> Result<()> {
        if range.is_empty() || range.start >= self.total {
            return Ok(());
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
        let previous = items.len();
        for entry in bytes
            .split(|b| *b == 0)
            .skip((range.start % STRIDE) as usize)
            .take(count)
        {
            items.push(parse(entry)?);
        }
        ensure!(
            items.len() == previous + count,
            "incomplete Git listing index"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sparse_pages_preserve_order_count_and_focus() -> Result<()> {
        for total in [0_u64, 1, 64, 257, 34000] {
            let mut builder = Builder::default();
            for n in 0..total {
                let kind = if n % 2 == 0 {
                    "100644 blob"
                } else {
                    "040000 tree"
                };
                builder
                    .append(format!("{kind} {n}").as_bytes(), n == 16)
                    .await?;
            }
            let index = builder.finish().await?;
            assert_eq!(index.files.file.is_some(), total == 34000);
            let split = total / 2;
            for start in [
                0,
                63,
                64,
                65,
                split.saturating_sub(1),
                split,
                total.saturating_sub(100),
                total,
                total + 1,
            ] {
                let page = index
                    .page(start..start + 100, |b| {
                        Ok(std::str::from_utf8(&b[12..])?.parse::<u64>()?)
                    })
                    .await?;
                assert_eq!(page.total, total);
                assert_eq!(page.focus, (total > 16).then_some(16));
                let expected = (1..total).step_by(2).chain((0..total).step_by(2));
                assert!(
                    page.items
                        .into_iter()
                        .eq(expected.skip(start as usize).take(100))
                );
            }
        }
        Ok(())
    }
}
