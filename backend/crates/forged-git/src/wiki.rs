use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat};
use serde::Serialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

use crate::{
    Layout, ReadRepository, nofollow_options,
    read_process::{command_for_path, inspect_repository},
    rename_exclusive,
};

const WIKI_IDENTITY: &str = ".forged-wiki-id";
const WIKI_BRANCH: &str = "refs/heads/main";
const PAGE_LIMIT: usize = 4 * 1024 * 1024;
const TREE_LIMIT: usize = 8 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize)]
pub struct WikiPage {
    name: String,
    updated_at: String,
    updated_by: String,
}

pub enum WikiChange<'a> {
    Update { content: &'a str, message: &'a str },
    Delete,
}

pub struct WikiRepository<'a> {
    base: &'a ReadRepository,
    path: PathBuf,
}

pub fn wiki_path(root: &Path, namespace: &str, name: &str) -> Result<PathBuf> {
    let base = Layout::new(root.to_owned(), PathBuf::new()).legacy_path(namespace, name)?;
    wiki_sibling(&base)
}

pub fn wiki_sibling(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_stem()
        .and_then(|part| part.to_str())
        .context("invalid Git repository name")?;
    Ok(path.with_file_name(format!("{name}.wiki.git")))
}

/// Accept unmarked wiki repositories, but never a normal repository or another wiki's data.
pub fn verify_wiki_identity(path: &Path, repository_id: i64) -> Result<()> {
    match fs::symlink_metadata(path.join(".forged-repo-id")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect ordinary repository identity"),
        Ok(_) => anyhow::bail!("wiki path belongs to an ordinary repository"),
    }
    if let Some(id) = read_wiki_identity(path)? {
        ensure!(id == repository_id, "wiki belongs to another repository");
    }
    Ok(())
}

pub fn valid_wiki_page_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b' '))
}

impl ReadRepository {
    pub async fn open_wiki(&self, create: bool) -> Result<Option<WikiRepository<'_>>> {
        let wiki = WikiRepository {
            base: self,
            path: wiki_sibling(&self.path)?,
        };
        let path = wiki.path.clone();
        let root = self.root.clone();
        let id = self.id;
        let exists = tokio::task::spawn_blocking(move || -> Result<bool> {
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error).context("inspect wiki directory"),
                Ok(metadata) => ensure!(metadata.is_dir(), "invalid wiki directory"),
            }
            ensure!(
                inspect_repository(&root, &path)?,
                "invalid bare wiki repository"
            );
            verify_wiki_identity(&path, id)?;
            for (entry, directory) in [("refs/heads", true), (WIKI_BRANCH, false)] {
                match fs::symlink_metadata(path.join(entry)) {
                    Ok(metadata) => ensure!(
                        if directory {
                            metadata.is_dir()
                        } else {
                            metadata.is_file()
                        },
                        "invalid wiki branch storage"
                    ),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("inspect wiki branch"),
                }
            }
            Ok(true)
        })
        .await??;
        if !exists {
            if !create {
                return Ok(None);
            }
            wiki.initialize().await?;
        }
        Ok(Some(wiki))
    }
}

impl WikiRepository<'_> {
    pub async fn list(&self) -> Result<Vec<WikiPage>> {
        let Some(commit) = self.head().await? else {
            return Ok(Vec::new());
        };
        let mut ls = self.command();
        ls.args(["ls-tree", "-r", "-z", &commit]);
        let bytes = self.checked(ls, None, TREE_LIMIT).await?;
        let mut pages = Vec::new();
        for item in bytes
            .split(|byte| *byte == 0)
            .filter(|part| !part.is_empty())
        {
            let (path, _) = match entry(item) {
                Some(entry) => entry,
                None => continue,
            };
            let Some(name) = path.strip_suffix(".md").filter(|name| readable_name(name)) else {
                continue;
            };
            let mut log = self.command();
            log.args(["log", "-1", "--format=%at%x00%an", &commit, "--", path]);
            let output = self.checked(log, None, 8192).await?;
            let (seconds, author) = std::str::from_utf8(&output)?
                .split_once('\0')
                .unwrap_or_default();
            let updated_at = seconds
                .parse()
                .ok()
                .and_then(|at| DateTime::from_timestamp(at, 0))
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
                .unwrap_or_default();
            pages.push(WikiPage {
                name: name.to_owned(),
                updated_by: author.trim_end_matches('\n').to_owned(),
                updated_at,
            });
        }
        Ok(pages)
    }

    pub async fn read(&self, name: &str) -> Result<Option<String>> {
        if !readable_name(name) {
            return Ok(None);
        }
        let Some(commit) = self.head().await? else {
            return Ok(None);
        };
        let Some(blob) = self.find_blob(&commit, &format!("{name}.md")).await? else {
            return Ok(None);
        };
        let mut cat = self.command();
        cat.args(["cat-file", "blob", &blob]);
        let bytes = self.checked(cat, None, PAGE_LIMIT).await?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// The caller holds the parent repository location and write-policy locks.
    /// Use a private index and publish the new commit with a compare-and-swap.
    pub async fn change(
        &self,
        name: &str,
        author: &str,
        email: &str,
        change: WikiChange<'_>,
    ) -> Result<Option<String>> {
        ensure!(valid_wiki_page_name(name), "invalid page name");
        let head = self.head().await?;
        let path = format!("{name}.md");
        if matches!(change, WikiChange::Delete) {
            let Some(commit) = &head else { return Ok(None) };
            if self.find_blob(commit, &path).await?.is_none() {
                return Ok(None);
            }
        }
        let identity_path = self.path.clone();
        let id = self.base.id;
        tokio::task::spawn_blocking(move || stamp_wiki_identity(&identity_path, id)).await??;
        let scratch = tokio::task::spawn_blocking(tempfile::tempdir).await??;
        let index = scratch.path().join("index");
        let mut read_tree = self.command();
        read_tree
            .env("GIT_INDEX_FILE", &index)
            .args(["read-tree", head.as_deref().unwrap_or("--empty")]);
        self.checked(read_tree, None, 4096).await?;
        let message = match change {
            WikiChange::Update { content, message } => {
                ensure!(content.len() <= PAGE_LIMIT, "wiki page is too large");
                let mut hash = self.command();
                hash.args(["hash-object", "-w", "--stdin"]);
                let blob = self.object(hash, Some(content.as_bytes())).await?;
                let mut add = self.command();
                add.env("GIT_INDEX_FILE", &index).args([
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("100644,{blob},{path}"),
                ]);
                self.checked(add, None, 4096).await?;
                if message.is_empty() {
                    format!("Update {name}")
                } else {
                    message.to_owned()
                }
            }
            WikiChange::Delete => {
                let size = head
                    .as_ref()
                    .context("missing wiki parent for deletion")?
                    .len();
                let removal = format!("0 {}\t{path}\n", "0".repeat(size));
                let mut remove = self.command();
                remove
                    .env("GIT_INDEX_FILE", &index)
                    .args(["update-index", "--index-info"]);
                self.checked(remove, Some(removal.as_bytes()), 4096).await?;
                format!("Delete {name}")
            }
        };
        let mut write_tree = self.command();
        write_tree.env("GIT_INDEX_FILE", &index).arg("write-tree");
        let tree = self.object(write_tree, None).await?;
        let mut commit = self.command();
        commit
            .envs([
                ("GIT_AUTHOR_NAME", author),
                ("GIT_AUTHOR_EMAIL", email),
                ("GIT_COMMITTER_NAME", author),
                ("GIT_COMMITTER_EMAIL", email),
            ])
            .args(["commit-tree", &tree, "-F", "-"]);
        if let Some(parent) = &head {
            commit.args(["-p", parent]);
        }
        let sha = self.object(commit, Some(message.as_bytes())).await?;
        let previous = head.unwrap_or_else(|| "0".repeat(sha.len()));
        let mut update = self.command();
        update.args(["update-ref", "--no-deref", WIKI_BRANCH, &sha, &previous]);
        self.checked(update, None, 4096).await?;
        Ok(Some(sha))
    }

    async fn initialize(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("wiki has no parent directory")?
            .to_owned();
        let temp = tokio::task::spawn_blocking(move || tempfile::tempdir_in(parent)).await??;
        let mut init = command_for_path(temp.path());
        init.args([
            "init",
            "--bare",
            "--initial-branch=main",
            "--object-format=sha1",
            "--template=",
        ]);
        self.checked(init, None, 4096).await?;
        let final_path = self.path.clone();
        let id = self.base.id;
        tokio::task::spawn_blocking(move || -> Result<()> {
            stamp_wiki_identity(temp.path(), id)?;
            for file in ["HEAD", "config"] {
                File::open(temp.path().join(file))?.sync_all()?;
            }
            rename_exclusive(temp.path(), &final_path)?;
            File::open(
                final_path
                    .parent()
                    .context("wiki has no parent directory")?,
            )?
            .sync_all()?;
            Ok(())
        })
        .await?
    }

    async fn head(&self) -> Result<Option<String>> {
        let mut symbolic = self.command();
        symbolic.args(["symbolic-ref", "--quiet", "HEAD"]);
        let branch = self.checked(symbolic, None, 512).await?;
        ensure!(
            std::str::from_utf8(&branch)?.trim_end() == WIKI_BRANCH,
            "invalid wiki HEAD"
        );
        let mut has_ref = self.command();
        has_ref.args(["show-ref", "--verify", "--quiet", WIKI_BRANCH]);
        let (status, _) = self.run(has_ref, None, 512).await?;
        if status.code() == Some(1) {
            return Ok(None);
        }
        ensure!(status.success(), "could not inspect wiki branch");
        let mut resolve = self.command();
        resolve.args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            "refs/heads/main^{commit}",
        ]);
        Ok(Some(self.object(resolve, None).await?))
    }

    async fn find_blob(&self, commit: &str, path: &str) -> Result<Option<String>> {
        let mut ls = self.command();
        ls.args(["ls-tree", "-r", "-z", commit, "--", path]);
        let bytes = self.checked(ls, None, 8192).await?;
        Ok(bytes
            .split(|byte| *byte == 0)
            .filter_map(entry)
            .find(|(name, _)| *name == path)
            .map(|(_, oid)| oid.to_owned()))
    }

    fn command(&self) -> Command {
        let mut command = command_for_path(&self.path);
        command.args([
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.fsyncObjectFiles=true",
            "-c",
            "core.fsync=committed",
        ]);
        command
    }

    async fn object(&self, command: Command, input: Option<&[u8]>) -> Result<String> {
        let output = self.checked(command, input, 512).await?;
        let oid = std::str::from_utf8(&output)?.trim_end();
        ensure!(object_id(oid), "invalid wiki object ID");
        Ok(oid.to_owned())
    }

    async fn checked(
        &self,
        command: Command,
        input: Option<&[u8]>,
        limit: usize,
    ) -> Result<Vec<u8>> {
        let (status, output) = self.run(command, input, limit).await?;
        ensure!(status.success(), "wiki Git operation failed: {status}");
        Ok(output)
    }

    async fn run(
        &self,
        mut command: Command,
        input: Option<&[u8]>,
        limit: usize,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut process = self.base.spawn(command)?;
        timeout(COMMAND_TIMEOUT, async {
            if let Some(input) = input {
                let mut stdin = process.take_stdin().context("missing Git stdin")?;
                stdin.write_all(input).await?;
            }
            let mut output = Vec::new();
            process
                .take_stdout()
                .context("missing Git stdout")?
                .take(limit as u64 + 1)
                .read_to_end(&mut output)
                .await?;
            ensure!(output.len() <= limit, "wiki Git output is too large");
            Ok((process.wait().await?, output))
        })
        .await
        .context("wiki Git operation timed out")?
    }
}

fn entry(bytes: &[u8]) -> Option<(&str, &str)> {
    let (metadata, path) = std::str::from_utf8(bytes).ok()?.split_once('\t')?;
    let (mode, blob) = metadata.split_once(" blob ")?;
    (matches!(mode, "100644" | "100755") && object_id(blob)).then_some((path, blob))
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn readable_name(value: &str) -> bool {
    value.len() <= 4096
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
        && value
            .split('/')
            .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
}

pub(crate) fn read_wiki_identity(path: &Path) -> Result<Option<i64>> {
    let mut options = nofollow_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.read(true).open(path.join(WIKI_IDENTITY)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open wiki identity"),
        Ok(file) => file,
    };
    ensure!(file.metadata()?.is_file(), "invalid wiki identity file");
    let mut value = String::new();
    file.take(32).read_to_string(&mut value)?;
    ensure!(value.len() < 32, "invalid wiki identity");
    let id = value.trim().parse().context("decode wiki identity")?;
    ensure!(id > 0, "invalid wiki identity");
    Ok(Some(id))
}

pub(crate) fn stamp_wiki_identity(path: &Path, id: i64) -> Result<()> {
    verify_wiki_identity(path, id)?;
    if read_wiki_identity(path)?.is_some() {
        return Ok(());
    }
    let mut marker = tempfile::NamedTempFile::new_in(path)?;
    writeln!(marker, "{id}")?;
    marker.as_file().sync_all()?;
    marker.persist_noclobber(path.join(WIKI_IDENTITY))?;
    File::open(path)?.sync_all()?;
    Ok(())
}
