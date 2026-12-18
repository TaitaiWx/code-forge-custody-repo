use anyhow::{Context, Result, ensure};
use forged_git::{GitProcess, ReadRepository};
use std::sync::Arc;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
};

use super::object_id;

const MAX_WORKFLOW_BYTES: u64 = 1024 * 1024;
const MAX_WORKFLOW_SOURCE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_WORKFLOW_DIRECTORY_BYTES: u64 = 512 * 1024;
const MAX_WORKFLOWS: usize = 128;
const NATIVE_WORKFLOWS: [&str; 2] = [".forge/workflow.yaml", ".forge/workflow.yml"];
const FORGE_WORKFLOWS: &str = ".forge/workflows";
const GITHUB_WORKFLOWS: &str = ".github/workflows";
const INVALID_DISCOVERY: &str =
    "Workflow discovery exceeded the configured limits or encountered an unsupported path.";

pub(super) fn workflow_path(path: &str) -> bool {
    !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(super) enum ExactWorkflowSource {
    Missing,
    Invalid,
    Source(Arc<Vec<u8>>),
}

pub(super) async fn exact_workflow_source(
    repo: &ReadRepository,
    commit: &str,
    path: &str,
) -> Result<ExactWorkflowSource> {
    if let Some(index) = workflow_index(repo, commit)
        && let Some(files) = index.get()
        && let Some(file) = files.iter().find(|file| file.path == path)
    {
        return read_source(repo, file).await;
    }
    let pathspec = format!(":(literal){path}");
    let Some(listing) = read_bounded(
        repo,
        &["ls-tree", "-zl", "--full-tree", commit, "--", &pathspec],
        MAX_WORKFLOW_DIRECTORY_BYTES,
        "read queued workflow path",
    )
    .await?
    else {
        return Ok(ExactWorkflowSource::Invalid);
    };
    let entries = tree_entries(&listing)?;
    let Some(entry) = entries.iter().find(|entry| entry.name == path) else {
        return Ok(ExactWorkflowSource::Missing);
    };
    let Some(file) = entry.workflow_file(path.to_owned()) else {
        return Ok(ExactWorkflowSource::Invalid);
    };
    read_source(repo, &file).await
}

async fn read_source(repo: &ReadRepository, file: &WorkflowFile) -> Result<ExactWorkflowSource> {
    let mut batch = None;
    let data = file.read_cached(repo, &mut batch).await?;
    if let Some(batch) = batch {
        batch.finish().await?;
    }
    Ok(ExactWorkflowSource::Source(data))
}

pub(super) async fn read_bounded(
    repo: &ReadRepository,
    args: &[&str],
    limit: u64,
    operation: &str,
) -> Result<Option<Vec<u8>>> {
    let mut process = repo.spawn_read(args).await?;
    let mut output = Vec::new();
    process
        .take_stdout()
        .context("Git output unavailable")?
        .take(limit + 1)
        .read_to_end(&mut output)
        .await?;
    if output.len() as u64 > limit {
        // Dropping the process terminates and reaps Git and its process group.
        return Ok(None);
    }
    let status = process.wait().await?;
    ensure!(status.success(), "{operation} failed: {status}");
    Ok(Some(output))
}

struct TreeEntry<'a> {
    mode: &'a str,
    kind: &'a str,
    object: &'a str,
    size: Option<u64>,
    name: &'a str,
}

#[derive(Clone)]
pub(super) struct WorkflowFile {
    pub(super) path: String,
    pub(super) object: String,
    pub(super) size: u64,
}

pub(super) struct WorkflowBlobs {
    child: GitProcess,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl WorkflowBlobs {
    pub(super) async fn open(repo: &ReadRepository) -> Result<Self> {
        let mut child = repo.spawn_blob_reader().await?;
        let input = child.take_stdin().context("missing workflow batch input")?;
        let output = child
            .take_stdout()
            .context("missing workflow batch output")?;
        Ok(Self {
            child,
            input,
            output: BufReader::new(output),
        })
    }

    pub(super) async fn read(&mut self, file: &WorkflowFile) -> Result<Vec<u8>> {
        ensure!(
            file.size <= MAX_WORKFLOW_BYTES && object_id(&file.object),
            "invalid workflow blob"
        );
        self.input
            .write_all(format!("{}\n", file.object).as_bytes())
            .await?;
        let expected = format!("{} blob {}\n", file.object, file.size);
        let mut header = Vec::with_capacity(expected.len());
        (&mut self.output)
            .take(128)
            .read_until(b'\n', &mut header)
            .await?;
        ensure!(header == expected.as_bytes(), "unexpected workflow blob");
        let mut data = vec![0; file.size as usize];
        self.output.read_exact(&mut data).await?;
        ensure!(
            self.output.read_u8().await? == b'\n',
            "invalid workflow delimiter"
        );
        Ok(data)
    }

    pub(super) async fn finish(mut self) -> Result<()> {
        drop(self.input);
        ensure!(self.child.wait().await?.success(), "workflow batch failed");
        Ok(())
    }
}

impl WorkflowFile {
    pub(super) async fn read_cached(
        &self,
        repo: &ReadRepository,
        blobs: &mut Option<WorkflowBlobs>,
    ) -> Result<Arc<Vec<u8>>> {
        static BLOBS: crate::object_cache::Slots<Arc<Vec<u8>>, 128> =
            crate::object_cache::Slots::new();
        let slot = if self.size <= 65536 {
            BLOBS.get(format!("{}/{}", repo.repository_id(), self.object))
        } else {
            Arc::default()
        };
        let data = slot
            .get_or_try_init(|| async {
                if blobs.is_none() {
                    *blobs = Some(WorkflowBlobs::open(repo).await?);
                }
                let batch = blobs.as_mut().context("missing workflow batch")?;
                batch
                    .read(self)
                    .await
                    .with_context(|| format!("read workflow {}", self.path))
                    .map(Arc::new)
            })
            .await?
            .clone();
        ensure!(data.len() as u64 == self.size, "unexpected workflow size");
        Ok(data)
    }
}

impl TreeEntry<'_> {
    fn workflow_file(&self, path: String) -> Option<WorkflowFile> {
        if !matches!(self.mode, "100644" | "100755") {
            return None;
        }
        let size = self.size.filter(|&size| size <= MAX_WORKFLOW_BYTES)?;
        Some(WorkflowFile {
            path,
            size,
            object: self.object.to_owned(),
        })
    }
}

fn tree_entries(bytes: &[u8]) -> Result<Vec<TreeEntry<'_>>> {
    decode_tree_entries(bytes, false).map(|(entries, _)| entries)
}

fn decode_tree_entries(bytes: &[u8], workflows_only: bool) -> Result<(Vec<TreeEntry<'_>>, bool)> {
    let mut entries = Vec::new();
    let mut invalid_path = false;
    for record in bytes
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
    {
        let separator = record
            .iter()
            .position(|&byte| byte == b'\t')
            .context("invalid tree record")?;
        let name = &record[separator + 1..];
        if workflows_only
            && !name
                .rsplit(|&byte| byte == b'.')
                .next()
                .is_some_and(|extension| {
                    name.contains(&b'.')
                        && (extension.eq_ignore_ascii_case(b"yaml")
                            || extension.eq_ignore_ascii_case(b"yml"))
                })
        {
            continue;
        }
        let metadata = std::str::from_utf8(&record[..separator])?;
        let name = match std::str::from_utf8(name) {
            Ok(name) => name,
            Err(_) if workflows_only => {
                invalid_path = true;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        entries.push(tree_entry(metadata, name)?);
    }
    Ok((entries, invalid_path))
}

fn tree_entry<'a>(metadata: &'a str, name: &'a str) -> Result<TreeEntry<'a>> {
    let mut fields = metadata.split_ascii_whitespace();
    let mode = fields.next().context("missing tree entry mode")?;
    let kind = fields.next().context("missing tree entry type")?;
    let object = fields.next().context("missing tree object ID")?;
    ensure!(object_id(object), "invalid tree object ID");
    let size = match fields.next().context("missing tree entry size")? {
        "-" if kind != "blob" => None,
        size => Some(
            size.parse()
                .context("Git did not report the workflow object size")?,
        ),
    };
    Ok(TreeEntry {
        mode,
        kind,
        object,
        size,
        name,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkflowDiscovery {
    ReportFailures,
    Scheduled,
}

#[derive(Default)]
pub(super) struct WorkflowSources {
    pub(super) files: Vec<WorkflowFile>,
    pub(super) invalid: Vec<(String, &'static str)>,
}

impl WorkflowSources {
    fn reject(&mut self, mode: WorkflowDiscovery, path: &str, reason: &'static str) {
        if mode == WorkflowDiscovery::ReportFailures
            && !self
                .invalid
                .iter()
                .any(|(failed_path, _)| failed_path == path)
        {
            self.invalid.push((path.to_owned(), reason));
        }
    }
}

fn workflow_index(
    repo: &ReadRepository,
    commit: &str,
) -> Option<Arc<tokio::sync::OnceCell<Vec<WorkflowFile>>>> {
    static INDEX: crate::object_cache::Slots<Vec<WorkflowFile>, 256> =
        crate::object_cache::Slots::new();
    object_id(commit).then(|| INDEX.get(format!("{}/{}", repo.repository_id(), commit)))
}

pub(super) async fn discover_workflow_files(
    repo: &ReadRepository,
    commit: &str,
    mode: WorkflowDiscovery,
) -> Result<WorkflowSources> {
    let index = workflow_index(repo, commit);
    if let Some(files) = index.as_ref().and_then(|slot| slot.get()) {
        return Ok(WorkflowSources {
            files: files.clone(),
            invalid: Vec::new(),
        });
    }
    let sources = scan_workflow_files(repo, commit, mode).await?;
    if mode == WorkflowDiscovery::ReportFailures
        && sources.invalid.is_empty()
        && sources.files.len() <= 16
        && sources.files.iter().all(|file| file.path.len() <= 256)
        && let Some(index) = index
    {
        let _ = index.set(sources.files.clone());
    }
    Ok(sources)
}

async fn scan_workflow_files(
    repo: &ReadRepository,
    commit: &str,
    mode: WorkflowDiscovery,
) -> Result<WorkflowSources> {
    let mut result = WorkflowSources::default();
    let Some(root) = read_bounded(
        repo,
        &[
            "ls-tree",
            "-zl",
            "--full-tree",
            commit,
            "--",
            NATIVE_WORKFLOWS[0],
            NATIVE_WORKFLOWS[1],
            FORGE_WORKFLOWS,
            GITHUB_WORKFLOWS,
        ],
        MAX_WORKFLOW_DIRECTORY_BYTES,
        "list push workflow paths",
    )
    .await?
    else {
        result.reject(mode, GITHUB_WORKFLOWS, INVALID_DISCOVERY);
        return Ok(result);
    };
    let listing_remaining = MAX_WORKFLOW_DIRECTORY_BYTES - root.len() as u64;
    let entries = tree_entries(&root)?;
    let mut native_present = false;
    for path in NATIVE_WORKFLOWS {
        if let Some(entry) = entries.iter().find(|entry| entry.name == path) {
            native_present = true;
            match entry.workflow_file(path.to_owned()) {
                Some(file) => result.files.push(file),
                None => result.reject(
                    mode,
                    path,
                    "The workflow must be a regular file no larger than 1 MiB.",
                ),
            }
        }
    }
    let directory_path =
        if native_present || entries.iter().any(|entry| entry.name == FORGE_WORKFLOWS) {
            FORGE_WORKFLOWS
        } else {
            GITHUB_WORKFLOWS
        };
    if let Some(directory) = entries.iter().find(|entry| entry.name == directory_path) {
        if directory.kind != "tree" {
            result.reject(
                mode,
                directory_path,
                "The workflows path must be a directory.",
            );
            return Ok(result);
        }
        let contents = read_bounded(
            repo,
            &["ls-tree", "-zl", directory.object],
            listing_remaining,
            "list workflow directory",
        )
        .await;
        let contents = match contents {
            Ok(Some(contents)) => contents,
            Err(_) if mode == WorkflowDiscovery::Scheduled => return Ok(result),
            Ok(None) => {
                result.reject(mode, directory_path, INVALID_DISCOVERY);
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        let (entries, invalid_path) = decode_tree_entries(&contents, true)?;
        if invalid_path {
            result.reject(mode, directory_path, INVALID_DISCOVERY);
        }
        let directory_start = result.files.len();
        let mut total_size = result.files.iter().map(|file| file.size).sum::<u64>();
        let mut remaining = MAX_WORKFLOWS - directory_start;
        for entry in entries {
            if entry.kind == "blob" || mode == WorkflowDiscovery::ReportFailures {
                if remaining == 0 {
                    result.reject(
                        mode,
                        directory_path,
                        "The commit exceeds the maximum number of workflows.",
                    );
                    break;
                }
                remaining -= 1;
                let path = format!("{directory_path}/{}", entry.name);
                if !workflow_path(&path) {
                    result.reject(mode, directory_path, INVALID_DISCOVERY);
                    continue;
                }
                let Some(file) = entry
                    .workflow_file(path.clone())
                    .filter(|file| total_size + file.size <= MAX_WORKFLOW_SOURCE_BYTES)
                else {
                    result.reject(
                        mode,
                        &path,
                        "The workflow is not a regular file or exceeds the workflow source budget.",
                    );
                    continue;
                };
                total_size += file.size;
                result.files.push(file);
            }
        }
        result.files[directory_start..].sort_unstable_by(|left, right| left.path.cmp(&right.path));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use forged_git::{RepositoryLayout, lock_repository_for_read, provision_repository};
    use std::time::Duration;

    #[tokio::test]
    async fn workflow_batch_reads_pinned_blobs_in_discovery_order_and_rejects_mismatch()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        provision_repository(
            root.path().to_owned(),
            "team".into(),
            "repo".into(),
            1,
            RepositoryLayout::Id,
        )
        .await
        .expect("provision repository")
        .complete(true)
        .await?;
        let lock = lock_repository_for_read(root.path(), 1, Duration::from_secs(5)).await?;
        let git = lock
            .open("team", "repo")
            .await?
            .context("missing repository")?;
        let body = format!("# {}\non: pull_request\n", "a".repeat(200_000));
        let files = [
            (".forge/workflow.yml", "on: push\n"),
            (".forge/workflows/a.yml", ""),
            (".forge/workflows/z.yaml", body.as_str()),
        ];
        let seed = git
            .prepare_initial_commit(&files, "author", "a@example.test", "workflows")
            .await?;
        let repo = seed.repository();
        let sources =
            discover_workflow_files(repo, seed.oid(), WorkflowDiscovery::ReportFailures).await?;
        assert!(sources.invalid.is_empty());
        assert_eq!(sources.files.len(), files.len());
        let index = workflow_index(repo, seed.oid()).unwrap();
        assert_eq!(index.get().unwrap().len(), files.len());
        assert!(workflow_index(repo, "main").is_none());
        assert!(
            workflow_index(repo, &"b".repeat(40))
                .unwrap()
                .get()
                .is_none()
        );
        for (path, body) in files {
            let ExactWorkflowSource::Source(data) =
                exact_workflow_source(repo, seed.oid(), path).await?
            else {
                anyhow::bail!("missing indexed workflow {path}");
            };
            assert_eq!(data.as_slice(), body.as_bytes());
        }
        assert!(matches!(
            exact_workflow_source(repo, seed.oid(), ".forge/workflows/not-present.yml").await?,
            ExactWorkflowSource::Missing
        ));
        let mut batch = WorkflowBlobs::open(repo).await?;
        for (file, (path, body)) in sources.files.iter().zip(files) {
            assert_eq!(file.path, path);
            assert_eq!(batch.read(file).await?, body.as_bytes());
        }
        batch.finish().await?;
        let mut missing = sources.files.into_iter().last().unwrap();
        missing.object = "0".repeat(40);
        let mut batch = WorkflowBlobs::open(repo).await?;
        assert!(
            tokio::time::timeout(Duration::from_secs(5), batch.read(&missing))
                .await?
                .is_err()
        );
        Ok(())
    }
}
