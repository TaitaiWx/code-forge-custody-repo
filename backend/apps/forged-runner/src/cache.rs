use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt, Permissions, PermissionsExt};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use globset::{GlobBuilder, GlobMatcher};
use regex::Regex;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::actions::is_cache;
use crate::client::{self, Client, Job, Values};
use crate::worker::Redactor;
use crate::workflow::{Step, cache_output, valid_relative};

mod pod;
pub(super) use pod::Pod;

const MAX_COMPRESSED: u64 = 512 << 20;
const MAX_EXPANDED: u64 = 1 << 30;
const MAX_TAR: u64 = MAX_EXPANDED + (64 << 20);
const MAX_ENTRIES: usize = 100_000;
const MOTION_LIMIT: Duration = Duration::from_secs(120);
const HOME_PREFIX: &str = ".forge-cache-home-";

static CACHE_HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{\{\s*hashFiles\(([^{}]*)\)\s*\}\}").unwrap());
static CACHE_RUNNER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{\{\s*runner\.(os|arch)\s*\}\}").unwrap());
static CACHE_OUTPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\{\{\s*(steps\.[A-Za-z0-9_-]+\.outputs\.cache-hit)\s*\}\}").unwrap()
});

pub struct Cache {
    workspace: PathBuf,
    home: String,
    container_home: String,
    enabled: bool,
    container: bool,
    outputs: Values,
    pending: Vec<CacheRequest>,
}

#[derive(Serialize)]
struct CacheRequest {
    key: String,
    version: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    restore_keys: Vec<String>,
    #[serde(skip)]
    paths: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Hit {
    hit: bool,
    restore_hit: bool,
    id: i64,
    size: u64,
    sha256: String,
}

impl Cache {
    pub fn new(workspace: &Path, job: &Job, steps: &[Step], container: bool) -> Option<Self> {
        if !steps.iter().any(|step| is_cache(&step.uses)) {
            return None;
        }
        let home = match tempfile::Builder::new()
            .prefix(HOME_PREFIX)
            .tempdir_in(workspace)
        {
            Ok(dir) => dir.keep(),
            Err(error) => {
                eprintln!("runner cache setup skipped for job {}: {error}", job.id);
                return None;
            }
        };
        let home = home.file_name()?.to_str()?.to_owned();
        let enabled = match job.trigger.as_str() {
            "schedule" => !job.git_ref.is_empty(),
            "push" | "manual" | "workflow_dispatch" => {
                let branch = job
                    .git_ref
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&job.git_ref);
                !branch.is_empty() && (branch != job.git_ref || !job.git_ref.starts_with("refs/"))
            }
            _ => false,
        };
        Some(Self {
            workspace: workspace.into(),
            container_home: format!("/workspace/{home}"),
            home,
            enabled,
            container,
            outputs: Values::new(),
            pending: Vec::new(),
        })
    }

    pub fn home_name(&self) -> &str {
        &self.home
    }

    pub fn container_home(&self) -> &str {
        &self.container_home
    }

    pub fn host_home(&self) -> PathBuf {
        self.workspace.join(&self.home)
    }

    pub fn outputs(&self) -> &Values {
        &self.outputs
    }

    pub fn resolve_output(&self, text: &str) -> String {
        CACHE_OUTPUT
            .replace_all(text, |capture: &regex::Captures<'_>| {
                self.outputs.get(&capture[1]).cloned().unwrap_or_default()
            })
            .into_owned()
    }

    pub async fn restore(
        &mut self,
        http: &Client,
        job: &Job,
        step: &Step,
        with: &Values,
        pod: Option<Pod<'_>>,
        pristine_checkout: bool,
    ) -> String {
        let output = cache_output(&step.id);
        self.outputs.insert(output.clone(), "false".into());
        if !self.enabled {
            return "Workflow cache is disabled for this trigger".into();
        }

        let request = {
            let image = match pod {
                Some(Pod::Guest(g)) => g.platform.cache_scope(),
                _ => job.image.clone(),
            };
            let workspace = self.workspace.clone();
            let with = with.clone();
            let os = match pod {
                Some(Pod::Guest(guest)) => guest.platform.os.clone(),
                _ if self.container => "linux".to_string(),
                _ => std::env::consts::OS.to_string(),
            };
            timeout(MOTION_LIMIT, async {
                let arch = match pod {
                    Some(pod) => pod.arch().await?,
                    None => std::env::consts::ARCH.to_owned(),
                };
                let snapshot = match pod {
                    Some(pod)
                        if !pristine_checkout
                            && with.values().any(|value| CACHE_HASH.is_match(value)) =>
                    {
                        Some(self.snapshot(pod, None).await?)
                    }
                    _ => None,
                };
                blocking(move |cancel| {
                    let workspace = snapshot
                        .as_ref()
                        .map_or(workspace.as_path(), |dir| dir.path());
                    build_request(workspace, &image, &with, &os, &arch, &cancel)
                })
                .await
            })
            .await
            .context("cache request timed out")
            .and_then(|result| result)
        };
        let request = match request {
            Ok(request) => request,
            Err(error) => return format!("Cache skipped: {error:#}"),
        };
        let result = timeout(
            MOTION_LIMIT,
            self.lookup_and_restore(http, job, &request, pod),
        )
        .await
        .context("cache restore timed out")
        .and_then(|result| result);
        let message = match result {
            Ok(Some(false)) => {
                self.outputs.insert(output, "true".into());
                return "Cache restored with the primary key".into();
            }
            Ok(Some(true)) => "Cache restored with a fallback key".into(),
            Ok(None) => "No matching cache".into(),
            Err(error) => format!("Cache restore skipped: {error:#}"),
        };
        self.pending.push(request);
        message
    }

    async fn lookup_and_restore(
        &self,
        http: &Client,
        job: &Job,
        input: &CacheRequest,
        pod: Option<Pod<'_>>,
    ) -> Result<Option<bool>> {
        let response = client::send(
            http.cache_request(Method::POST, job, "/lookup").json(input),
            &[StatusCode::OK],
        )
        .await?;
        let hit: Hit = client::decode(response, 4096).await?;
        if !hit.hit {
            return Ok(None);
        }
        ensure!(
            hit.id > 0 && hit.size > 0 && hit.size <= MAX_COMPRESSED && hit.sha256.len() == 64,
            "invalid cache metadata"
        );
        let mut response = client::send(
            http.cache_request(Method::GET, job, &format!("/{}", hit.id)),
            &[StatusCode::OK],
        )
        .await?;
        let mut file = tokio::fs::File::from_std(tempfile::tempfile()?);
        let mut digest = Sha256::new();
        let mut count = 0;
        while let Some(bytes) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            count += bytes.len() as u64;
            ensure!(
                count <= hit.size,
                "cache data failed size or checksum validation"
            );
            digest.update(&bytes);
            file.write_all(&bytes).await?;
        }
        ensure!(
            count == hit.size && hex::encode(digest.finalize()) == hit.sha256,
            "cache data failed size or checksum validation"
        );
        file.flush().await?;
        let file = file.into_std().await;
        let staging = pod.map(|_| self.staging()).transpose()?;
        let workspace = staging
            .as_ref()
            .map_or_else(|| self.workspace.clone(), |stage| stage.path().to_owned());
        let home = self.home.clone();
        let paths = input.paths.clone();
        blocking(move |cancel| unpack(file, &workspace, &home, &paths, &cancel)).await?;
        if let (Some(pod), Some(stage)) = (pod, staging) {
            pod.upload(stage.path()).await?;
        }
        Ok(Some(hit.restore_hit))
    }

    pub fn has_pending_writes(&self) -> bool {
        !self.pending.is_empty()
    }

    pub async fn save(&self, http: &Client, job: &Job, redactor: &Redactor) {
        for input in &self.pending {
            if let Err(error) = self.save_one(http, job, input).await {
                eprintln!(
                    "runner job {}: {}",
                    job.id,
                    redactor.mask(&format!("Cache save skipped: {error:#}")),
                );
            }
        }
    }

    async fn save_one(&self, http: &Client, job: &Job, input: &CacheRequest) -> Result<()> {
        let workspace = self.workspace.clone();
        let home = self.home.clone();
        let paths = input.paths.clone();
        let packed = blocking(move |cancel| pack(&workspace, &home, &paths, &cancel)).await?;
        let Some(file) = packed else {
            return Ok(());
        };
        let length = file.metadata()?.len();
        let file = tokio::fs::File::from_std(file);
        client::send(
            http.cache_request(Method::PUT, job, "")
                .query(&[("key", &input.key), ("version", &input.version)])
                .header(reqwest::header::CONTENT_TYPE, "application/gzip")
                .header(reqwest::header::CONTENT_LENGTH, length)
                .body(reqwest::Body::wrap_stream(ReaderStream::new(file))),
            &[
                StatusCode::CREATED,
                StatusCode::FORBIDDEN,
                StatusCode::CONFLICT,
            ],
        )
        .await?;
        Ok(())
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce(CancellationToken) -> Result<T> + Send + 'static,
) -> Result<T> {
    let token = CancellationToken::new();
    let cancellation = token.clone().drop_guard();
    let result = tokio::task::spawn_blocking(move || operation(token)).await?;
    drop(cancellation);
    result
}

fn build_request(
    workspace: &Path,
    image: &str,
    with: &Values,
    os: &str,
    arch: &str,
    cancel: &CancellationToken,
) -> Result<CacheRequest> {
    let value = |name| with.get(name).map_or("", String::as_str);
    let mut paths = Vec::new();
    for name in value("path")
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let (volume, name) = name
            .strip_prefix("~/")
            .map_or(("work", name), |name| ("home", name));
        let name = name.strip_prefix("./").unwrap_or(name);
        let name = name.strip_suffix('/').unwrap_or(name);
        ensure!(
            valid_path(name) && name != "~" && !name.contains(['*', '?', '[']),
            "cache paths must name files or directories under the workspace or job home"
        );
        paths.push(format!("{volume}/{name}"));
    }
    ensure!(
        (1..=128).contains(&paths.len()),
        "expected 1 to 128 cache paths"
    );
    paths.sort();
    let arch = match arch {
        "x86_64" => "amd64",
        "x86" | "i386" | "i686" => "386",
        "aarch64" => "arm64",
        other => other,
    };
    let runner_arch = match arch {
        "amd64" => "X64".into(),
        "386" => "X86".into(),
        other => other.to_ascii_uppercase(),
    };
    let os = if os == "macos" { "darwin" } else { os };
    let runner_os = match os {
        "linux" => "Linux",
        "darwin" => "macOS",
        "windows" => "Windows",
        other => other,
    };
    let root = Dir::open_ambient_dir(workspace, ambient_authority())?;
    let key = |input: &str| -> Result<String> {
        let rendered = CACHE_RUNNER.replace_all(input.trim(), |capture: &regex::Captures<'_>| {
            if &capture[1] == "os" {
                runner_os.to_owned()
            } else {
                runner_arch.clone()
            }
        });
        let mut result = String::new();
        let mut start = 0;
        for capture in CACHE_HASH.captures_iter(&rendered) {
            let expression = capture.get(0).unwrap();
            result.push_str(&rendered[start..expression.start()]);
            result.push_str(&hash_files(&root, &parse_patterns(&capture[1])?, cancel)?);
            start = expression.end();
        }
        result.push_str(&rendered[start..]);
        ensure!(
            !result.is_empty()
                && result.len() <= 512
                && !result.contains("${{")
                && !result.contains(['\0', '\n', '\r']),
            "cache key is empty, too long, or uses an unsupported expression"
        );
        Ok(result)
    };
    let mut version = Sha256::new();
    version.update(format!("{os}/{arch} {image}\n"));
    for path in &paths {
        version.update(format!("{path}\n"));
    }
    let restore_keys = value("restore-keys")
        .lines()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .take(21)
        .map(key)
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        restore_keys.len() <= 20,
        "at most 20 restore keys are supported"
    );
    Ok(CacheRequest {
        key: key(value("key"))?,
        version: hex::encode(version.finalize()),
        restore_keys,
        paths,
    })
}

fn valid_path(name: &str) -> bool {
    name.len() <= 4096
        && name.bytes().filter(|byte| *byte == b'/').count() <= 64
        && valid_relative(name)
        && !name.contains(['\\', '\0', '\n', '\r'])
        && name
            .split('/')
            .all(|part| !part.eq_ignore_ascii_case(".git") && !part.starts_with(HOME_PREFIX))
}

struct Pattern {
    exclude: bool,
    parts: Vec<Option<GlobMatcher>>,
}

impl Pattern {
    fn matches(&self, name: &str) -> bool {
        let name = name.split('/').collect::<Vec<_>>();
        let mut matches = vec![false; name.len() + 1];
        matches[0] = true;
        for part in &self.parts {
            if let Some(part) = part {
                for index in (1..matches.len()).rev() {
                    matches[index] = matches[index - 1] && part.is_match(name[index - 1]);
                }
                matches[0] = false;
            } else {
                for index in 1..matches.len() {
                    matches[index] |= matches[index - 1];
                }
            }
        }
        matches[name.len()]
    }
}

fn parse_patterns(mut text: &str) -> Result<Vec<Pattern>> {
    let mut patterns = Vec::new();
    text = text.trim();
    while !text.is_empty() {
        let quote = text.chars().next().unwrap();
        ensure!(
            matches!(quote, '\'' | '"') && patterns.len() < 20,
            "hashFiles expects up to 20 quoted file patterns"
        );
        let (pattern, rest) = text[1..]
            .split_once(quote)
            .context("hashFiles pattern is missing its closing quote")?;
        let (pattern, exclude) = pattern
            .strip_prefix('!')
            .map_or((pattern, false), |pattern| (pattern, true));
        let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
        ensure!(valid_path(pattern), "invalid cache hashFiles pattern");
        let parts = pattern
            .split('/')
            .map(|part| {
                if part == "**" {
                    Ok(None)
                } else {
                    let literal_braces = part.replace('{', "\\{").replace('}', "\\}");
                    Ok(Some(
                        GlobBuilder::new(&literal_braces)
                            .backslash_escape(true)
                            .build()?
                            .compile_matcher(),
                    ))
                }
            })
            .collect::<Result<_>>()?;
        patterns.push(Pattern { exclude, parts });
        text = rest.trim();
        if !text.is_empty() {
            text = text
                .strip_prefix(',')
                .context("hashFiles patterns must be separated by commas")?
                .trim();
            ensure!(
                !text.is_empty(),
                "hashFiles patterns must be separated by commas"
            );
        }
    }
    ensure!(!patterns.is_empty(), "hashFiles requires a file pattern");
    Ok(patterns)
}

fn hash_files(root: &Dir, patterns: &[Pattern], cancel: &CancellationToken) -> Result<String> {
    let mut combined = Sha256::new();
    let mut remaining = 64 << 20;
    let mut count = 0;
    let mut any = false;
    walk(
        root,
        "",
        &mut count,
        cancel,
        &mut |parent, name, relative, info| {
            if info.is_file()
                && patterns
                    .iter()
                    .rfind(|pattern| pattern.matches(relative))
                    .is_some_and(|pattern| !pattern.exclude)
            {
                let mut file = open_file(parent, name)?;
                let mut digest = Sha256::new();
                let mut buffer = [0; 16384];
                loop {
                    check_canceled(cancel)?;
                    let bytes = file.read(&mut buffer)?;
                    ensure!(bytes <= remaining, "cache hashFiles reached its read limit");
                    remaining -= bytes;
                    if bytes == 0 {
                        break;
                    }
                    digest.update(&buffer[..bytes]);
                }
                any = true;
                combined.update(digest.finalize());
            }
            Ok(())
        },
    )?;
    if any {
        Ok(hex::encode(combined.finalize()))
    } else {
        Ok(String::new())
    }
}

fn walk(
    dir: &Dir,
    prefix: &str,
    visited: &mut usize,
    cancel: &CancellationToken,
    visit: &mut impl FnMut(&Dir, &str, &str, &cap_std::fs::Metadata) -> Result<()>,
) -> Result<()> {
    let mut names = Vec::new();
    for entry in dir.entries()? {
        check_canceled(cancel)?;
        *visited += 1;
        ensure!(
            *visited <= MAX_ENTRIES,
            "workflow cache exceeds its file count limit"
        );
        names.push(entry?.file_name());
    }
    names.sort();
    for name in names {
        check_canceled(cancel)?;
        let Some(name) = name.to_str() else { continue };
        let relative = if prefix.is_empty() {
            name.into()
        } else {
            format!("{prefix}/{name}")
        };
        if !valid_path(&relative) {
            continue;
        }
        let info = dir.symlink_metadata(name)?;
        visit(dir, name, &relative, &info)?;
        if info.is_dir() {
            walk(&open_dir(dir, name)?, &relative, visited, cancel, visit)?;
        }
    }
    Ok(())
}

fn check_canceled(cancel: &CancellationToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        return Err(io::Error::other("cache operation canceled"));
    }
    Ok(())
}

fn open_file(dir: &Dir, name: &str) -> io::Result<File> {
    let file = open_at(dir, name, false)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("cache target is not a regular file"));
    }
    Ok(file)
}

fn open_dir(dir: &Dir, name: &str) -> io::Result<Dir> {
    open_at(dir, name, true).map(Dir::from_std_file)
}

// Each component is opened relative to the already verified parent. O_NOFOLLOW
// also handles a running step replacing a component after inspection.
fn open_at(dir: &Dir, name: &str, directory: bool) -> io::Result<File> {
    debug_assert!(!name.contains('/') && name != "." && name != "..");
    let name = CString::new(Path::new(name).as_os_str().as_bytes())?;
    let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // openat returned a fresh descriptor owned by the caller.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn open_parent(root: &Dir, relative: &str, create: bool) -> io::Result<Dir> {
    let mut dir = root.try_clone()?;
    for part in relative.split('/').filter(|part| !part.is_empty()) {
        dir = match open_dir(&dir, part) {
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                dir.create_dir(part)?;
                open_dir(&dir, part)?
            }
            result => result?,
        };
    }
    Ok(dir)
}

fn archive_member(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn volume(root: &Dir, home: &str, name: &str) -> Result<Dir> {
    match name {
        "work" => Ok(root.try_clone()?),
        "home" => Ok(open_dir(root, home)?),
        _ => bail!("invalid workflow cache volume"),
    }
}

struct BoundedWriter<W> {
    writer: W,
    remaining: u64,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("compressed cache exceeds 512 MiB"));
        }
        let written = self.writer.write(bytes)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

struct CancelReader<'a, R>(&'a CancellationToken, R);

impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        check_canceled(self.0)?;
        self.1.read(bytes)
    }
}

fn pack(
    workspace: &Path,
    home: &str,
    targets: &[String],
    cancel: &CancellationToken,
) -> Result<Option<File>> {
    let root = Dir::open_ambient_dir(workspace, ambient_authority())?;
    let compressed = BoundedWriter {
        writer: tempfile::tempfile()?,
        remaining: MAX_COMPRESSED,
    };
    let mut archive = tar::Builder::new(GzEncoder::new(compressed, Compression::default()));
    let mut seen = BTreeSet::new();
    let mut size = 0;
    let mut visited = 0;
    for target in targets {
        check_canceled(cancel)?;
        let (volume_name, relative) = target.split_once('/').unwrap();
        let volume = volume(&root, home, volume_name)?;
        let (directory, name) = archive_member(relative);
        let parent = match open_parent(&volume, directory, false) {
            Ok(parent) => parent,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let initial = match parent.symlink_metadata(name) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            initial.is_dir() || initial.is_file(),
            "cache target is not a regular file or directory"
        );
        let mut visit = |parent: &Dir, name: &str, relative: &str, info: &cap_std::fs::Metadata| {
            let member = format!("{volume_name}/{relative}");
            if (!info.is_dir() && !info.is_file()) || seen.contains(&member) {
                return Ok(());
            }
            let length = if info.is_file() { info.len() } else { 0 };
            ensure!(
                seen.len() < MAX_ENTRIES && length <= MAX_EXPANDED - size,
                "workflow cache exceeds its size or file count limit"
            );
            let mut header = tar::Header::new_gnu();
            header.set_mode(info.permissions().mode() & 0o777);
            header.set_size(length);
            if info.is_dir() {
                header.set_entry_type(tar::EntryType::Directory);
                archive.append_data(&mut header, &member, io::empty())?;
            } else {
                let file = open_file(parent, name)?;
                ensure!(
                    file.metadata()?.len() == length,
                    "cache file changed while packing"
                );
                header.set_entry_type(tar::EntryType::Regular);
                archive.append_data(
                    &mut header,
                    &member,
                    CancelReader(cancel, file.take(length)),
                )?;
            }
            seen.insert(member);
            size += length;
            Ok(())
        };
        visit(&parent, name, relative, &initial)?;
        if initial.is_dir() {
            walk(
                &open_dir(&parent, name)?,
                relative,
                &mut visited,
                cancel,
                &mut visit,
            )?;
        }
    }
    let mut file = archive.into_inner()?.finish()?.writer;
    if seen.is_empty() {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(Some(file))
}

fn unpack(
    mut file: File,
    workspace: &Path,
    home: &str,
    targets: &[String],
    cancel: &CancellationToken,
) -> Result<()> {
    let root = Dir::open_ambient_dir(workspace, ambient_authority())?;
    let mut members = BTreeMap::new();
    file.seek(SeekFrom::Start(0))?;
    walk_archive(&mut file, targets, cancel, |member, is_dir, _, _| {
        ensure!(
            members.insert(member.to_owned(), is_dir).is_none(),
            "workflow cache contains duplicate files"
        );
        let (volume_name, relative) = member.split_once('/').unwrap();
        let base = volume(&root, home, volume_name)?;
        let (parent, name) = if is_dir {
            (relative, "")
        } else {
            archive_member(relative)
        };
        match open_parent(&base, parent, false) {
            Ok(dir) if !name.is_empty() => match dir.symlink_metadata(name) {
                Ok(info) => ensure!(info.is_file(), "cache destination is not a regular file"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })?;
    for member in members.keys() {
        let mut part = member.as_str();
        while let Some((parent, _)) = part.rsplit_once('/') {
            ensure!(
                members.get(parent) != Some(&false),
                "workflow cache path has a file as a parent"
            );
            part = parent;
        }
    }
    file.seek(SeekFrom::Start(0))?;
    walk_archive(&mut file, targets, cancel, |member, is_dir, mode, data| {
        let (volume_name, relative) = member.split_once('/').unwrap();
        let base = volume(&root, home, volume_name)?;
        if is_dir {
            open_parent(&base, relative, true)?;
            return Ok(());
        }
        let (parent, name) = archive_member(relative);
        let dir = open_parent(&base, parent, true)?;
        let temporary = format!(".forge-cache-{}", crate::random_hex()?);
        let mut content = dir.open_with(
            &temporary,
            OpenOptions::new().write(true).create_new(true).mode(0o600),
        )?;
        let result = (|| {
            io::copy(data, &mut content)?;
            content.set_permissions(Permissions::from_mode(mode & 0o777))?;
            dir.rename(&temporary, &dir, name)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = dir.remove_file(&temporary);
        }
        result
    })
}

fn walk_archive(
    file: &mut File,
    targets: &[String],
    cancel: &CancellationToken,
    mut visit: impl FnMut(&str, bool, u32, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let decompressed = MultiGzDecoder::new(CancelReader(cancel, file)).take(MAX_TAR + 1);
    let mut archive = tar::Archive::new(decompressed);
    let mut size = 0;
    for (index, entry) in archive.entries()?.enumerate() {
        let mut entry = entry?;
        check_canceled(cancel)?;
        ensure!(
            index < MAX_ENTRIES && entry.size() <= MAX_EXPANDED - size,
            "workflow cache exceeds its size or file count limit"
        );
        size += entry.size();
        let kind = entry.header().entry_type();
        let bytes = entry.path_bytes();
        let member = std::str::from_utf8(&bytes)?;
        let member = if kind.is_dir() {
            member.strip_suffix('/').unwrap_or(member)
        } else {
            member
        };
        ensure!(
            (kind == tar::EntryType::Regular || kind == tar::EntryType::Directory)
                && valid_path(member)
                && targets.iter().any(|target| member == target
                    || member
                        .strip_prefix(target)
                        .is_some_and(|suffix| suffix.starts_with('/'))),
            "archive contains a file outside the requested cache paths or an unsupported file type"
        );
        let member = member.to_owned();
        visit(&member, kind.is_dir(), entry.header().mode()?, &mut entry)?;
    }
    let mut decompressed = archive.into_inner();
    let mut footer = Vec::new();
    decompressed.by_ref().take(1537).read_to_end(&mut footer)?;
    ensure!(
        footer.len() <= 1536 && footer.iter().all(|byte| *byte == 0) && decompressed.limit() != 0,
        "invalid workflow cache archive footer"
    );
    Ok(())
}
