use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use tokio::io::AsyncReadExt;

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
    Source(Vec<u8>),
}

pub(super) async fn exact_workflow_source(
    repo: &ReadRepository,
    commit: &str,
    path: &str,
) -> Result<ExactWorkflowSource> {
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
    let Some(data) = read_bounded(
        repo,
        &["cat-file", "blob", &file.object],
        file.size,
        "read queued workflow blob",
    )
    .await?
    else {
        return Ok(ExactWorkflowSource::Invalid);
    };
    Ok(ExactWorkflowSource::Source(data))
}

pub(super) async fn read_bounded(
    repo: &ReadRepository,
    args: &[&str],
    limit: u64,
    operation: &str,
) -> Result<Option<Vec<u8>>> {
    let mut process = repo.spawn_read(args)?;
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

pub(super) struct WorkflowFile {
    pub(super) path: String,
    pub(super) object: String,
    pub(super) size: u64,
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

pub(super) async fn discover_workflow_files(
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
