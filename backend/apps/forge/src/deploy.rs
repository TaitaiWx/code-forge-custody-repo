use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use reqwest::{Url, blocking::Client, redirect::Policy};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

/// Apply an application release, check readiness and roll back on failure.
#[derive(Args)]
pub(crate) struct Options {
    /// Executable that installs the new revision. Inherits the CI job environment.
    #[arg(long)]
    apply: PathBuf,
    /// Executable that restores the previous revision. Must be idempotent.
    #[arg(long)]
    rollback: PathBuf,
    #[arg(long)]
    health_url: Url,
    /// Require a JSON status field with this exact value, e.g. ready.
    #[arg(long)]
    expect_status: Option<String>,
    /// Readiness deadline for each revision, in seconds.
    #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u64).range(1..=1800))]
    timeout: u64,
    #[arg(long, default_value_t=300, value_parser=clap::value_parser!(u64).range(1..=7200), help="Deadline in seconds for each deployment hook")]
    hook_timeout: u64,
    #[arg(long, requires_all=["sha256","previous_artifact","previous_sha256"], help="Stage both artifacts and verify the live SHA-256 before and after deployment")]
    artifact: Option<PathBuf>,
    #[arg(long, requires = "artifact")]
    sha256: Option<String>,
    #[arg(long, requires = "artifact")]
    previous_artifact: Option<PathBuf>,
    #[arg(long, requires = "artifact")]
    previous_sha256: Option<String>,
}

struct Release {
    path: tempfile::TempPath,
    digest: String,
}

impl Release {
    fn stage(path: &Path, expected: &str) -> Result<Self> {
        ensure!(
            expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid SHA-256"
        );
        let mut options = std::fs::File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let mut input = options.read(true).open(path)?;
        ensure!(
            input.metadata()?.is_file(),
            "expected regular release artifact"
        );
        let mut file = tempfile::NamedTempFile::new()?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
            file.write_all(&buffer[..n])?;
        }
        let digest = format!("{:x}", hash.finalize());
        ensure!(
            digest.eq_ignore_ascii_case(expected),
            "SHA-256 mismatch for {}",
            path.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o400))?;
        }
        Ok(Self {
            path: file.into_temp_path(),
            digest,
        })
    }
}

fn hook(command: &mut Command, limit: Duration, release: Option<&Release>) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .env_remove("FORGE_DEPLOY_ARTIFACT")
        .env_remove("FORGE_DEPLOY_SHA256");
    if let Some(r) = release {
        command
            .env("FORGE_DEPLOY_ARTIFACT", &r.path)
            .env("FORGE_DEPLOY_SHA256", &r.digest);
    }
    let mut child = command.spawn().context("start deployment hook")?;
    let end = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "hook exited with {status}");
            return Ok(());
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            #[cfg(unix)]
            if unsafe { libc::killpg(i32::try_from(child.id())?, libc::SIGKILL) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    child.kill()?;
                    child.wait()?;
                    return Err(error.into());
                }
            }
            #[cfg(not(unix))]
            child.kill()?;
            child.wait()?;
            bail!("hook exceeded {limit:?}");
        }
        sleep(left.min(Duration::from_millis(50)));
    }
}

fn healthy(
    status: reqwest::StatusCode,
    mime: &str,
    body: impl std::io::Read,
    expected: Option<&str>,
    digest: Option<&str>,
) -> bool {
    let mime = mime.split(';').next().unwrap_or_default().trim();
    if !matches!(status.as_u16(), 200 | 204)
        || mime.eq_ignore_ascii_case("text/html")
        || mime.eq_ignore_ascii_case("application/xhtml+xml")
    {
        return false;
    }
    if expected.is_none() && digest.is_none() {
        return true;
    }
    let mut data = Vec::new();
    body.take(65537).read_to_end(&mut data).is_ok()
        && data.len() <= 65536
        && serde_json::from_slice::<serde_json::Value>(&data).is_ok_and(|v| {
            expected.is_none_or(|status| v["status"] == status)
                && digest.is_none_or(|sha| v["sha256"] == sha)
        })
}

#[test]
fn readiness_rejects_html_redirects_and_stale_status() {
    use reqwest::StatusCode;
    let ready = br#"{"status":"ready"}"#.as_slice();
    assert!(!healthy(
        StatusCode::OK,
        "Text/HTML; charset=utf-8",
        ready,
        None,
        None
    ));
    assert!(!healthy(StatusCode::FOUND, "", ready, None, None));
    assert!(!healthy(StatusCode::ACCEPTED, "", ready, None, None));
    assert!(!healthy(
        StatusCode::OK,
        "application/json",
        ready,
        Some("healthy"),
        None
    ));
    assert!(healthy(
        StatusCode::OK,
        "application/json",
        ready,
        Some("ready"),
        None
    ));
}

fn ready(
    client: &Client,
    url: &Url,
    timeout: Duration,
    expected: Option<&str>,
    digest: Option<&str>,
) -> Result<()> {
    let end = Instant::now() + timeout;
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "readiness deadline expired");
        if client
            .get(url.clone())
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .timeout(remaining.min(Duration::from_secs(4)))
            .send()
            .is_ok_and(|mut r| {
                let mime = r
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                healthy(r.status(), &mime, &mut r, expected, digest)
            })
        {
            return Ok(());
        }
        sleep(
            end.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2)),
        );
    }
}

pub(crate) fn run(options: Options) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let url = &options.health_url;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "expected a credential-free HTTP(S) readiness URL"
    );
    let apply = options.apply.canonicalize()?;
    let rollback = options.rollback.canonicalize()?;
    ensure!(
        apply != rollback,
        "apply and rollback must be different programs"
    );
    for path in [&apply, &rollback] {
        let meta = path.metadata()?;
        ensure!(meta.is_file(), "expected a regular deployment hook");
        #[cfg(unix)]
        ensure!(
            meta.permissions().mode() & 0o111 != 0,
            "expected an executable deployment hook"
        );
    }
    let client = Client::builder().redirect(Policy::none()).build()?;
    let releases = match (
        options.artifact,
        options.sha256,
        options.previous_artifact,
        options.previous_sha256,
    ) {
        (Some(path), Some(sha), Some(old), Some(previous)) => {
            ensure!(
                !sha.eq_ignore_ascii_case(&previous),
                "rollback must restore a distinct artifact"
            );
            Some((
                Release::stage(&path, &sha)?,
                Release::stage(&old, &previous)?,
            ))
        }
        (None, None, None, None) => None,
        _ => bail!("both releases require a path and SHA-256"),
    };
    deploy(
        &apply,
        &rollback,
        Duration::from_secs(options.hook_timeout),
        releases.as_ref(),
        |release| {
            ready(
                &client,
                url,
                Duration::from_secs(options.timeout),
                options.expect_status.as_deref(),
                release.map(|r| r.digest.as_str()),
            )
        },
    )
}

fn deploy(
    apply: &Path,
    rollback: &Path,
    hook_timeout: Duration,
    releases: Option<&(Release, Release)>,
    verify: impl Fn(Option<&Release>) -> Result<()>,
) -> Result<()> {
    if let Some((_, previous)) = releases {
        verify(Some(previous))
            .context("live release is not ready with the previous SHA-256, no hooks executed")?;
    }
    let install = |path: &Path, release: Option<&Release>| {
        hook(&mut Command::new(path), hook_timeout, release)
            .with_context(|| format!("run {}", path.display()))?;
        verify(release)
    };
    if let Err(error) = install(apply, releases.map(|r| &r.0)) {
        eprintln!("release failed: {error:#}; restoring previous revision");
        install(rollback, releases.map(|r| &r.1))
            .context("rollback failed, check the environment")?;
        bail!("release failed, previous revision is ready");
    }
    println!("release is ready");
    Ok(())
}

#[test]
fn release_is_pinned_before_apply() -> Result<()> {
    let mut source = tempfile::NamedTempFile::new()?;
    source.write_all(b"abc")?;
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(Release::stage(source.path(), &"0".repeat(64)).is_err());
    let staged = Release::stage(source.path(), digest)?;
    source.write_all(b"def")?;
    assert_eq!(std::fs::read(&staged.path)?, b"abc");
    let json = serde_json::json!({"status":"ready","sha256":digest}).to_string();
    for (sha, ok) in [(digest, true), ("stale", false)] {
        assert_eq!(
            healthy(
                reqwest::StatusCode::OK,
                "application/json",
                json.as_bytes(),
                Some("ready"),
                Some(sha)
            ),
            ok
        );
    }
    Ok(())
}

#[test]
fn deploy_rejects_stale_rollback_before_running_hooks() -> Result<()> {
    let mut source = tempfile::NamedTempFile::new()?;
    source.write_all(b"previous")?;
    let previous = Release::stage(source.path(), &format!("{:x}", Sha256::digest(b"previous")))?;
    source.write_all(b"-next")?;
    let next = Release::stage(
        source.path(),
        &format!("{:x}", Sha256::digest(b"previous-next")),
    )?;
    let releases = (next, previous);
    let error = deploy(
        &source.path().join("apply"),
        &source.path().join("rollback"),
        Duration::from_secs(1),
        Some(&releases),
        |release| {
            assert_eq!(release.unwrap().digest, releases.1.digest);
            bail!("live digest changed")
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("no hooks executed"));
    assert_eq!(error.root_cause().to_string(), "live digest changed");
    Ok(())
}

#[cfg(unix)]
#[test]
fn slow_hook_expires_before_rollback() {
    let error = hook(
        Command::new("sleep").arg("10"),
        Duration::from_millis(100),
        None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("exceeded"));
}
