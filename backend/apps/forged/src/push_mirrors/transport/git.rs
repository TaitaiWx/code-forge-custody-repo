use std::{
    collections::BTreeMap,
    env, io,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
};

use anyhow::{Result, anyhow, bail, ensure};
use forged_git::ReadRepository;
use tempfile::TempDir;
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    runtime::Handle,
};
use url::Url;

use super::{AttemptLocks, Change, parse_refs};

const MAX_REFS_OUTPUT: usize = 16 << 20;
const MAX_DIAGNOSTIC_OUTPUT: usize = 64 << 10;
const SOURCE_REF_ERROR: &str = "could not read the source branch and tag refs";
const ATOMIC_UNSUPPORTED: &str = "fatal: the receiving end does not support --atomic push";
const ASKPASS: &str = r#"#!/bin/sh
case "$1" in
  Username*) printf '%s\n' "$FORGED_MIRROR_USERNAME" ;;
  Password*) printf '%s\n' "$FORGED_MIRROR_CREDENTIAL" ;;
  *) exit 1 ;;
esac
"#;

#[derive(Clone, Copy)]
pub(super) enum ObjectFormat {
    Sha1,
    Sha256,
}

impl ObjectFormat {
    fn init_option(self) -> &'static str {
        match self {
            Self::Sha1 => "--object-format=sha1",
            Self::Sha256 => "--object-format=sha256",
        }
    }

    pub(super) fn valid_oid(self, value: &str) -> bool {
        let len = match self {
            Self::Sha1 => 40,
            Self::Sha256 => 64,
        };
        value.len() == len
            && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            && value.bytes().any(|byte| byte != b'0')
    }
}

pub(super) struct Source {
    directory: PathBuf,
    pub(super) format: ObjectFormat,
}

impl Source {
    pub(super) async fn read(repo: &ReadRepository) -> Result<Self> {
        let mut process = repo
            .spawn_read(&["rev-parse", "--show-object-format", "--absolute-git-dir"])
            .map_err(|_| anyhow!(SOURCE_REF_ERROR))?;
        let stdout = process
            .take_stdout()
            .ok_or_else(|| anyhow!(SOURCE_REF_ERROR))?;
        let output = capture(stdout, MAX_DIAGNOSTIC_OUTPUT)
            .await
            .map_err(|_| anyhow!(SOURCE_REF_ERROR))?;
        let status = process
            .wait()
            .await
            .map_err(|_| anyhow!(SOURCE_REF_ERROR))?;
        ensure!(status.success(), "{SOURCE_REF_ERROR}");
        let (format, path) = if let Some(path) = output.strip_prefix(b"sha1\n") {
            (ObjectFormat::Sha1, path)
        } else if let Some(path) = output.strip_prefix(b"sha256\n") {
            (ObjectFormat::Sha256, path)
        } else {
            bail!("the source uses an unsupported Git object format");
        };
        let directory = output_path(path)
            .ok_or_else(|| anyhow!("invalid local repository object directory"))?;
        Ok(Self { directory, format })
    }
}

pub(super) enum PushResult {
    Sent,
    AtomicUnsupported,
}

struct Scratch {
    directory: TempDir,
    _locks: Arc<AttemptLocks>,
}

impl Scratch {
    fn path(&self) -> &Path {
        self.directory.path()
    }
}

pub(super) struct Transport<'a> {
    scratch: Arc<Scratch>,
    helpers: PathBuf,
    destination: &'a Url,
    username: &'a str,
    credential: &'a str,
}

impl<'a> Transport<'a> {
    pub(super) async fn prepare(
        source: &Source,
        locks: Arc<AttemptLocks>,
        destination: &'a Url,
        username: &'a str,
        credential: &'a str,
    ) -> Result<Self> {
        ensure!(
            destination.has_host()
                && destination.username().is_empty()
                && destination.password().is_none()
                && destination.query().is_none()
                && destination.fragment().is_none(),
            "invalid push mirror destination"
        );
        let helper = match destination.scheme() {
            "http" => "git-remote-http",
            "https" => "git-remote-https",
            _ => bail!("invalid push mirror destination"),
        };
        ensure!(
            credential.is_empty()
                || (!username.is_empty()
                    && !username.contains(':')
                    && !username.chars().any(char::is_control)
                    && !credential.chars().any(char::is_control)),
            "invalid push mirror credentials"
        );
        let directory = tempfile::Builder::new()
            .prefix("forged-push-mirror-")
            .tempdir()
            .map_err(|_| anyhow!("could not prepare temporary Git storage"))?;
        let scratch = Arc::new(Scratch {
            directory,
            _locks: locks,
        });
        let helpers = stage_helpers(&scratch, helper).await?;
        let transport = Self {
            scratch,
            helpers,
            destination,
            username,
            credential,
        };
        let mut command = transport.command(false);
        command.args([
            "init",
            "--bare",
            "--template=",
            "--quiet",
            source.format.init_option(),
        ]);
        let status = run(command, &transport.scratch, 0)
            .await
            .map_err(|_| anyhow!("could not initialize temporary Git storage"))?
            .status;
        ensure!(
            status.success(),
            "could not initialize temporary Git storage"
        );

        let objects = source.directory.join("objects");
        let mut alternates = objects.as_os_str().as_encoded_bytes().to_vec();
        alternates.push(b'\n');
        fs::write(
            transport.scratch.path().join("objects/info/alternates"),
            alternates,
        )
        .await
        .map_err(|_| anyhow!("could not mount local repository objects in the mirror"))?;
        if !credential.is_empty() {
            write_askpass(transport.scratch.path())
                .await
                .map_err(|_| anyhow!("could not start the destination credential helper"))?;
        }
        Ok(transport)
    }

    fn command(&self, remote: bool) -> Command {
        let mut command = base_command(&self.helpers.join("git"), self.scratch.path());
        command
            .env("GIT_EXEC_PATH", &self.helpers)
            .env("PATH", &self.helpers)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "http.followRedirects=false",
                "-c",
                "http.sslVerify=true",
                "-c",
                "http.proxy=",
                "-c",
                "credential.helper=",
                "-c",
                "push.gpgSign=false",
            ]);
        if remote && !self.credential.is_empty() {
            command
                .env("GIT_ASKPASS", "./askpass")
                .env("FORGED_MIRROR_USERNAME", self.username)
                .env("FORGED_MIRROR_CREDENTIAL", self.credential);
        }
        command
    }

    pub(super) async fn source_refs(&self, source: &Source) -> Result<BTreeMap<String, String>> {
        let mut command = self.command(false);
        command
            .env("GIT_ALLOW_PROTOCOL", "")
            .arg("--git-dir")
            .arg(&source.directory)
            .args([
                "for-each-ref",
                "--format=%(objectname)%09%(refname)%09%(symref)",
                "refs/heads/",
                "refs/tags/",
            ]);
        let output = run(command, &self.scratch, MAX_REFS_OUTPUT)
            .await
            .map_err(|_| anyhow!(SOURCE_REF_ERROR))?;
        // Git may skip a broken ref with a warning and still exit successfully.
        // A skipped source ref must not be mistaken for a deletion.
        ensure!(
            output.status.success() && output.stderr.is_empty(),
            "{SOURCE_REF_ERROR}"
        );
        ensure!(
            output.stdout.len() < MAX_REFS_OUTPUT,
            "{SOURCE_REF_ERROR} (too many refs)"
        );
        parse_refs(&output.stdout, source.format, true)
    }

    pub(super) async fn remote_refs(
        &self,
        format: ObjectFormat,
        changes: &[Change],
    ) -> Result<BTreeMap<String, String>> {
        let mut command = self.command(true);
        command
            .args([
                "ls-remote",
                "--refs",
                "--heads",
                "--tags",
                "--",
                self.destination.as_str(),
            ])
            .args(changes.iter().map(|change| &change.name));
        let output = self.remote_output(command, MAX_REFS_OUTPUT).await?;
        if !output.status.success() {
            return Err(remote_error(&output));
        }
        ensure!(
            output.stdout.len() < MAX_REFS_OUTPUT,
            "the destination advertised too many refs to process safely"
        );
        parse_refs(&output.stdout, format, false)
    }

    pub(super) async fn is_ancestor(&self, before: &str, after: &str) -> Result<bool> {
        let mut command = self.command(false);
        command.args(["merge-base", "--is-ancestor", before, after]);
        let output = run(command, &self.scratch, 0)
            .await
            .map_err(|_| anyhow!("could not check the source branch ancestry"))?;
        // A remote-only object cannot be proven to be an ancestor.
        Ok(output.status.success())
    }

    pub(super) async fn push(&self, changes: &[Change], atomic: bool) -> Result<PushResult> {
        let mut command = self.command(true);
        command.args([
            "push",
            "--porcelain",
            "--no-progress",
            "--no-verify",
            "--no-follow-tags",
            "--recurse-submodules=no",
        ]);
        if atomic {
            command.arg("--atomic");
        }
        for change in changes {
            let before = change.before.as_deref().unwrap_or_default();
            command.arg(format!("--force-with-lease={}:{before}", change.name));
        }
        command.args(["--", self.destination.as_str()]);
        for change in changes {
            let after = change.after.as_deref().unwrap_or_default();
            command.arg(format!("{after}:{}", change.name));
        }
        let output = self.remote_output(command, MAX_DIAGNOSTIC_OUTPUT).await?;
        if output.status.success() {
            return Ok(PushResult::Sent);
        }
        if atomic
            && output
                .stderr
                .split_inclusive(|&byte| byte == b'\n')
                .any(|line| line.strip_suffix(b"\n") == Some(ATOMIC_UNSUPPORTED.as_bytes()))
        {
            return Ok(PushResult::AtomicUnsupported);
        }
        Err(remote_error(&output))
    }

    async fn remote_output(&self, command: Command, limit: usize) -> Result<CommandOutput> {
        run(command, &self.scratch, limit)
            .await
            .map_err(|_| anyhow!("the destination Git request failed"))
    }
}

fn base_command(executable: &Path, scratch: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .current_dir(scratch)
        .env_clear()
        .env("LC_ALL", "C")
        .env("HOME", scratch)
        .env("XDG_CONFIG_HOME", scratch)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "http:https")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command
}

async fn stage_helpers(scratch: &Arc<Scratch>, helper: &str) -> Result<PathBuf> {
    const ERROR: &str = "could not prepare the Git HTTP transport";
    let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let git = env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("git"))
        .find(|candidate| executable(candidate))
        .ok_or_else(|| anyhow!(ERROR))?;
    let mut command = base_command(&git, scratch.path());
    command.arg("--exec-path").env("PATH", path);
    let output = run(command, scratch, MAX_DIAGNOSTIC_OUTPUT)
        .await
        .map_err(|_| anyhow!(ERROR))?;
    ensure!(output.status.success(), "{ERROR}");
    let remote = output_path(&output.stdout)
        .ok_or_else(|| anyhow!(ERROR))?
        .join(helper);
    ensure!(executable(&remote), "{ERROR}");

    // Git's WebDAV fallback does not pass leases to git-http-push.
    // Leave that helper outside Git's private executable search path.
    let private = scratch
        .path()
        .canonicalize()
        .map_err(|_| anyhow!(ERROR))?
        .join("exec");
    env::join_paths([&private]).map_err(|_| anyhow!(ERROR))?;
    fs::create_dir(&private).await.map_err(|_| anyhow!(ERROR))?;
    stage_executable(&git, &private.join("git"))
        .await
        .map_err(|_| anyhow!(ERROR))?;
    stage_executable(&remote, &private.join(helper))
        .await
        .map_err(|_| anyhow!(ERROR))?;
    Ok(private)
}

#[cfg(unix)]
async fn stage_executable(source: &Path, destination: &Path) -> io::Result<()> {
    fs::symlink(source, destination).await
}

#[cfg(not(unix))]
async fn stage_executable(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        metadata.is_file()
    })
}

fn output_path(output: &[u8]) -> Option<PathBuf> {
    let bytes = output.strip_suffix(b"\n")?;
    if bytes
        .iter()
        .any(|&byte| matches!(byte, b'\n' | b'\r' | b'\0'))
    {
        return None;
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(bytes).ok()?);
    path.is_absolute().then_some(path)
}

#[cfg(unix)]
async fn write_askpass(directory: &Path) -> io::Result<()> {
    use tokio::io::AsyncWriteExt;

    let mut script = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(directory.join("askpass"))
        .await?;
    script.write_all(ASKPASS.as_bytes()).await?;
    script.flush().await
}

#[cfg(not(unix))]
async fn write_askpass(_: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

struct CommandOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn remote_error(output: &CommandOutput) -> anyhow::Error {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if [
        "authentication failed",
        "returned error: 401",
        "returned error: 403",
        "could not read username",
    ]
    .into_iter()
    .any(|needle| stderr.contains(needle))
    {
        anyhow!("the destination rejected the mirror credentials or write permission")
    } else if stderr.contains("certificate") || stderr.contains("ssl") {
        anyhow!("the destination TLS connection failed verification")
    } else if stderr.contains("stale info")
        || output
            .stdout
            .split(|&byte| byte == b'\n')
            .any(|line| line.starts_with(b"!\t") && line.ends_with(b" (stale info)"))
    {
        anyhow!("a destination ref changed during the mirror attempt")
    } else {
        anyhow!("the destination Git request failed")
    }
}

struct GitChild {
    child: Option<Child>,
    scratch: Arc<Scratch>,
    runtime: Handle,
}

async fn run(
    mut command: Command,
    scratch: &Arc<Scratch>,
    limit: usize,
) -> io::Result<CommandOutput> {
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    drop(command);
    let mut process = GitChild {
        child: Some(child),
        scratch: Arc::clone(scratch),
        runtime: Handle::current(),
    };
    let child = process.child.as_mut().expect("Git child just spawned");
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing Git stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing Git stderr"))?;
    let (stdout, stderr) = tokio::try_join!(
        capture(stdout, limit),
        capture(stderr, MAX_DIAGNOSTIC_OUTPUT)
    )?;
    let status = child.wait().await?;
    drop(process.child.take());
    Ok(CommandOutput {
        status,
        stdout,
        stderr,
    })
}

impl Drop for GitChild {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        #[cfg(unix)]
        if let Some(pid) = child.id().and_then(|id| libc::pid_t::try_from(id).ok()) {
            // The child starts its own process group, including remote helpers.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = child.start_kill();
        let scratch = Arc::clone(&self.scratch);
        self.runtime.spawn(async move {
            let _ = child.wait().await;
            drop(scratch);
        });
    }
}

async fn capture(mut stream: impl AsyncRead + Unpin, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Ok(output);
        }
        let keep = count.min(limit - output.len());
        output.extend_from_slice(&buffer[..keep]);
    }
}
