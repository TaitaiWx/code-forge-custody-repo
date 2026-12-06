use super::{
    HistorySnapshot, SecretHistoryLock, before, ensure_time,
    objects::{HistoryInput, object_id, read_line},
};
use crate::{ReadRepository, secret_scan::valid_object_id};
use anyhow::{Context, Result, ensure};
use std::io;
use std::path::{Path, PathBuf};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::time::Instant;

const MANIFEST_NAME: &str = "forged-secret-history-";
const MANIFEST_TEMP: &str = ".forged-secret-history-";
const MANIFEST_HEADER_BYTES: u64 = 2;

pub(super) fn path(repository: &Path, generation: i64) -> PathBuf {
    repository.join(format!("{MANIFEST_NAME}{generation}"))
}

impl ReadRepository {
    pub(super) async fn write_history_manifest(
        &self,
        lock: &SecretHistoryLock,
        path: &Path,
        deadline: Instant,
        tips: &[String],
        shallow: bool,
    ) -> Result<HistorySnapshot> {
        let temporary = tempfile::Builder::new()
            .prefix(MANIFEST_TEMP)
            .tempfile_in(&self.path)?;
        let mut manifest = BufWriter::new(fs::File::from_std(temporary.as_file().try_clone()?));
        before(deadline, async {
            manifest
                .write_all(if shallow { b"1\n" } else { b"0\n" })
                .await?;
            Ok(())
        })
        .await?;
        let mut total = 0i64;
        if !tips.is_empty() {
            self.history_git(
                &lock.file,
                deadline,
                &["rev-list", "--objects", "--no-object-names", "--stdin"],
                Some(HistoryInput::Ids(tips)),
                async |mut stdout| {
                    let mut line = Vec::new();
                    let mut width = None;
                    while read_line(&mut stdout, &mut line).await? {
                        ensure!(
                            valid_object_id(&line)
                                && *width.get_or_insert(line.len()) == line.len(),
                            "invalid Git history traversal response"
                        );
                        line.push(b'\n');
                        manifest.write_all(&line).await?;
                        total += 1;
                    }
                    Ok(())
                },
            )
            .await?;
        }
        before(deadline, async {
            manifest.flush().await?;
            manifest.get_ref().sync_all().await?;
            Ok(())
        })
        .await?;
        drop(manifest);
        ensure_time(deadline)?;
        // Publish only a complete, synced worklist while both repository locks are held.
        temporary
            .persist(path)
            .map_err(|error| error.error)
            .context("publish Git history scan manifest")?;
        #[cfg(unix)]
        before(deadline, async {
            fs::File::open(&self.path).await?.sync_all().await?;
            Ok(())
        })
        .await
        .context("sync Git history scan manifest directory")?;
        Ok(HistorySnapshot { total, shallow })
    }
}

pub(super) async fn clear(repository: &Path, deadline: Instant) -> Result<()> {
    before(deadline, async {
        let mut entries = fs::read_dir(repository).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            if name.starts_with(MANIFEST_NAME.as_bytes())
                || name.starts_with(MANIFEST_TEMP.as_bytes())
            {
                ensure_time(deadline)?;
                match std::fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).context("remove Git history scan manifest");
                    }
                }
            }
        }
        Ok(())
    })
    .await
}

pub(super) struct Manifest {
    pub(super) snapshot: HistorySnapshot,
    file: BufReader<fs::File>,
    width: usize,
}

pub(super) async fn open(path: &Path) -> Result<Option<Manifest>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open Git history scan manifest"),
    };
    let metadata = file.metadata().await?;
    ensure!(metadata.is_file(), "invalid Git history scan manifest");
    let mut file = BufReader::new(file);
    let mut header = [0; MANIFEST_HEADER_BYTES as usize];
    file.read_exact(&mut header).await?;
    ensure!(
        matches!(&header, b"0\n" | b"1\n"),
        "invalid Git history scan manifest"
    );
    let bytes = metadata
        .len()
        .checked_sub(MANIFEST_HEADER_BYTES)
        .context("invalid Git history scan manifest")?;
    let (total, width) = if bytes == 0 {
        (0, 0)
    } else {
        let mut line = Vec::new();
        ensure!(
            read_line(&mut file, &mut line).await? && valid_object_id(&line),
            "invalid Git history scan manifest"
        );
        let width = line.len() + 1;
        ensure!(
            bytes % width as u64 == 0,
            "invalid Git history scan manifest"
        );
        (i64::try_from(bytes / width as u64)?, width)
    };
    Ok(Some(Manifest {
        snapshot: HistorySnapshot {
            total,
            shallow: &header == b"1\n",
        },
        file,
        width,
    }))
}

impl Manifest {
    pub(super) async fn read_ids(mut self, checked: i64, count: usize) -> Result<Vec<String>> {
        let offset = MANIFEST_HEADER_BYTES + checked as u64 * self.width as u64;
        let mut raw = vec![0; count * self.width];
        self.file.seek(io::SeekFrom::Start(offset)).await?;
        self.file.read_exact(&mut raw).await?;
        raw.chunks_exact(self.width)
            .map(|line| {
                object_id(
                    line.strip_suffix(b"\n")
                        .context("invalid Git history scan manifest")?,
                )
            })
            .collect()
    }
}
