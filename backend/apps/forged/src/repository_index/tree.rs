use std::str;

use anyhow::{Context, Result, ensure};
use forged_git::{GitProcess, ReadRepository};
use forged_store::IndexFile;
use futures_util::{Stream, StreamExt, pin_mut, stream};
use tokio::{
    fs::File,
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader,
        BufWriter,
    },
    process::{ChildStdin, ChildStdout},
};

const MAX_TREE_RECORD: u64 = 64 * 1024;
const MAX_FILE_BYTES: usize = 256 * 1024;
const MAX_FILES: usize = 10_000;
const MAX_LICENSE_BYTES: usize = 1024 * 1024;
const LICENSE_PATHS: [&str; 6] = [
    "LICENSE",
    "LICENSE.md",
    "LICENSE.txt",
    "COPYING",
    "COPYING.md",
    "COPYING.txt",
];

struct Blob<'a> {
    path: &'a str,
    oid: &'a str,
    size: usize,
}

pub(super) async fn license_file(repo: &ReadRepository, oid: &str) -> Result<(String, Vec<u8>)> {
    let mut args = vec!["ls-tree", "-zl", oid, "--"];
    args.extend(LICENSE_PATHS);
    let (status, records) = repo.read_output(&args).await?;
    ensure!(
        status.success(),
        "git ls-tree could not read the license files"
    );
    let records = records
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(parse_tree_record)
        .collect::<Result<Vec<_>>>()?;
    for path in LICENSE_PATHS {
        if let Some(blob) = records.iter().flatten().find(|blob| blob.path == path) {
            if blob.size > MAX_LICENSE_BYTES {
                return Ok((path.to_owned(), Vec::new()));
            }
            let (status, bytes) = repo.read_output(&["cat-file", "blob", blob.oid]).await?;
            ensure!(
                status.success(),
                "git cat-file could not read the license file"
            );
            return Ok((path.to_owned(), bytes));
        }
    }
    Ok((String::new(), Vec::new()))
}

/// Finish enumerating and reading Git objects before acquiring a DB writer.
/// The private, automatically removed spool keeps memory use bounded.
pub(super) async fn stage_files(
    repo: &ReadRepository,
    oid: &str,
) -> Result<impl Stream<Item = Result<IndexFile>> + use<>> {
    let spool = tokio::task::spawn_blocking(tempfile::tempfile)
        .await?
        .context("create temporary repository index")?;
    let mut writer = BufWriter::new(File::from_std(spool));
    let files = index_files(repo, oid)?;
    pin_mut!(files);
    let mut count = 0;
    while let Some(file) = files.next().await {
        let file = file?;
        writer.write_u32(u32::try_from(file.path.len())?).await?;
        writer.write_u32(u32::try_from(file.content.len())?).await?;
        writer.write_all(file.path.as_bytes()).await?;
        writer.write_all(file.content.as_bytes()).await?;
        count += 1;
    }
    writer.flush().await?;
    let mut spool = writer.into_inner();
    spool.rewind().await?;
    Ok(stream::try_unfold(
        (BufReader::new(spool), count),
        |(mut reader, remaining)| async move {
            if remaining == 0 {
                return Ok(None);
            }
            let path_len = reader.read_u32().await? as usize;
            let content_len = reader.read_u32().await? as usize;
            let mut path = vec![0; path_len];
            let mut content = vec![0; content_len];
            reader.read_exact(&mut path).await?;
            reader.read_exact(&mut content).await?;
            let file = IndexFile {
                path: String::from_utf8(path)?,
                content: String::from_utf8(content)?,
            };
            Ok(Some((file, (reader, remaining - 1))))
        },
    ))
}

pub(crate) fn index_files(
    repo: &ReadRepository,
    oid: &str,
) -> Result<impl Stream<Item = Result<IndexFile>>> {
    let mut tree = repo.spawn_read(&["ls-tree", "-zrl", oid])?;
    let tree_output = tree
        .take_stdout()
        .context("git ls-tree output unavailable")?;
    let mut objects = repo.spawn_read_with_input(&["cat-file", "--batch"])?;
    let objects_input = objects
        .take_stdin()
        .context("git cat-file input unavailable")?;
    let objects_output = objects
        .take_stdout()
        .context("git cat-file output unavailable")?;
    Ok(stream::try_unfold(
        IndexReader {
            tree,
            tree_output: BufReader::new(tree_output),
            objects,
            objects_input,
            objects_output: BufReader::new(objects_output),
            indexed: 0,
        },
        IndexReader::next_file,
    ))
}

struct IndexReader {
    tree: GitProcess,
    tree_output: BufReader<ChildStdout>,
    objects: GitProcess,
    objects_input: ChildStdin,
    objects_output: BufReader<ChildStdout>,
    indexed: usize,
}

impl IndexReader {
    async fn next_file(mut self) -> Result<Option<(IndexFile, Self)>> {
        let mut record = Vec::new();
        loop {
            if self.indexed == MAX_FILES {
                // Drop the tree reader here so very large trees don't keep
                // enumerating files beyond the per-repository cap.
                return Ok(None);
            }
            if !read_field(&mut self.tree_output, 0, MAX_TREE_RECORD, &mut record).await? {
                ensure!(self.tree.wait().await?.success(), "git ls-tree failed");
                drop(self.objects_input);
                ensure!(self.objects.wait().await?.success(), "git cat-file failed");
                return Ok(None);
            }
            let Some(blob) = parse_tree_record(&record)? else {
                continue;
            };
            if blob.size > MAX_FILE_BYTES || skip_path(blob.path) {
                continue;
            }
            self.objects_input.write_all(blob.oid.as_bytes()).await?;
            self.objects_input.write_all(b"\n").await?;
            let mut header = Vec::new();
            ensure!(
                read_field(&mut self.objects_output, b'\n', 256, &mut header).await?,
                "git cat-file ended before the requested blob"
            );
            let expected = format!("{} blob {}", blob.oid, blob.size);
            ensure!(
                header == expected.as_bytes(),
                "git cat-file returned an unexpected blob"
            );
            let mut content = vec![0; blob.size];
            self.objects_output.read_exact(&mut content).await?;
            ensure!(
                self.objects_output.read_u8().await? == b'\n',
                "invalid Git blob delimiter"
            );
            if content.contains(&0) {
                continue;
            }
            let Ok(content) = String::from_utf8(content) else {
                continue;
            };
            self.indexed += 1;
            return Ok(Some((
                IndexFile {
                    path: blob.path.to_owned(),
                    content,
                },
                self,
            )));
        }
    }
}

fn parse_tree_record(record: &[u8]) -> Result<Option<Blob<'_>>> {
    let tab = record
        .iter()
        .position(|&byte| byte == b'\t')
        .context("invalid Git tree entry")?;
    let (metadata, path) = (&record[..tab], &record[tab + 1..]);
    let Ok(path) = str::from_utf8(path) else {
        return Ok(None);
    };
    let mut fields = str::from_utf8(metadata)?.split_ascii_whitespace();
    fields.next().context("missing Git tree entry mode")?;
    if fields.next() != Some("blob") {
        return Ok(None);
    }
    let oid = fields.next().context("missing tree object ID")?;
    ensure!(
        matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid tree object ID"
    );
    let size = fields.next().context("missing blob size")?.parse()?;
    Ok(Some(Blob { path, oid, size }))
}

fn skip_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some()
            && matches!(
                part,
                "node_modules"
                    | "vendor"
                    | "dist"
                    | "build"
                    | ".git"
                    | "target"
                    | ".next"
                    | ".cache"
                    | ".venv"
                    | "__pycache__"
                    | ".idea"
            )
        {
            return true;
        }
    }
    [".min.js", ".min.css", ".map", ".lock", ".sum"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

pub(super) async fn read_field(
    reader: &mut (impl AsyncBufRead + Unpin),
    delimiter: u8,
    limit: u64,
    buffer: &mut Vec<u8>,
) -> Result<bool> {
    buffer.clear();
    let read = reader.take(limit + 1).read_until(delimiter, buffer).await?;
    if read == 0 {
        return Ok(false);
    }
    ensure!(
        read as u64 <= limit && buffer.pop() == Some(delimiter),
        "invalid or oversized Git output field"
    );
    Ok(true)
}
