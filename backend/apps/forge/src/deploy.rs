use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use reqwest::{Url, blocking::Client, redirect::Policy};
use std::{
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
    /// Readiness deadline for each revision, in seconds.
    #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u64).range(1..=1800))]
    timeout: u64,
}

fn hook(path: &Path) -> Result<()> {
    let status = Command::new(path)
        .status()
        .with_context(|| format!("run {}", path.display()))?;
    ensure!(status.success(), "{} exited with {status}", path.display());
    Ok(())
}

fn ready(client: &Client, url: &Url, timeout: Duration) -> Result<()> {
    let end = Instant::now() + timeout;
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        ensure!(!remaining.is_zero(), "readiness deadline expired");
        if client
            .get(url.clone())
            .timeout(remaining.min(Duration::from_secs(4)))
            .send()
            .is_ok_and(|r| r.status().is_success())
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
    let wait = || ready(&client, url, Duration::from_secs(options.timeout));
    if let Err(error) = hook(&apply).and_then(|_| wait()) {
        eprintln!("release failed: {error:#}; restoring previous revision");
        hook(&rollback)
            .and_then(|_| wait())
            .context("rollback failed, check the environment")?;
        bail!("release failed, previous revision is ready");
    }
    println!("release is ready");
    Ok(())
}
