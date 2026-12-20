use crate::{
    client::{Client, Job, send},
    workflow::{Step, valid_relative},
};
use anyhow::{Context, Result, ensure};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions, OpenOptionsExt},
};
use reqwest::StatusCode;
use std::{env, io::Read, path::Path, process::Stdio};
use tokio::{io::AsyncWriteExt, process::Command};

pub enum Source<'a> {
    Local(&'a Path),
    Guest(&'a crate::platform::Guest<'a>),
}

pub async fn publish(client: &Client, job: &Job, source: Source<'_>, steps: &[Step]) -> Result<()> {
    if job.trigger != "push" || !matches!(job.git_ref.as_str(), "main" | "refs/heads/main") {
        return Ok(());
    }
    let Ok(repository) = env::var("FORGED_RUNNER_SIGN_REPOSITORY") else {
        return Ok(());
    };
    if repository != format!("{}/{}", job.repo.owner, job.repo.name) {
        return Ok(());
    }
    for step in steps.iter().filter(|s| {
        s.uses.starts_with("actions/upload-artifact@")
            && s.with.get("sign").is_some_and(|v| v == "true")
    }) {
        let name = step
            .with
            .get("name")
            .context("missing signed artifact name")?;
        let path = step
            .with
            .get("path")
            .context("missing signed artifact path")?;
        ensure!(
            valid_relative(path)
                && (1..=100).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "invalid signed artifact"
        );
        const LIMIT: u64 = 2 << 20;
        let manifest = match source {
            Source::Guest(guest) => guest.manifest(path, LIMIT).await?,
            Source::Local(workspace) => {
                let dir = Dir::open_ambient_dir(workspace, ambient_authority())?;
                let file = dir.open_with(
                    format!("{path}/SHA256SUMS"),
                    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK),
                )?;
                ensure!(file.metadata()?.is_file(), "missing checksum manifest");
                let mut manifest = Vec::new();
                file.take(LIMIT + 1).read_to_end(&mut manifest)?;
                manifest
            }
        };
        ensure!(
            (1..=LIMIT as usize).contains(&manifest.len()),
            "invalid manifest size"
        );
        let key = Path::new(
            &env::var_os("CREDENTIALS_DIRECTORY").context("missing signing credentials")?,
        )
        .join("artifact-key");
        let mut child = Command::new("/usr/bin/ssh-keygen")
            .args([
                "-Y",
                "sign",
                "-q",
                "-n",
                &format!("forge-{name}-{}-{}", job.id, job.commit_sha),
                "-f",
            ])
            .arg(key)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        child.stdin.take().unwrap().write_all(&manifest).await?;
        let output = child.wait_with_output().await?;
        ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "artifact signing failed"
        );
        send(
            client
                .artifact_request(job, &format!("{name}.sig"))?
                .body(output.stdout),
            &[StatusCode::CREATED],
        )
        .await?;
    }
    Ok(())
}
