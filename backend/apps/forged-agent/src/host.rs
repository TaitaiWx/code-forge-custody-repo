use crate::{Agent, docker, valid_hash};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    time::Duration,
};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

async fn systemctl(args: &[&str]) -> Result<String> {
    let output = timeout(
        Duration::from_secs(360),
        Command::new("/usr/bin/systemctl")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        output.status.success(),
        "systemctl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn activate(root: &Path, target: &Path) -> Result<()> {
    let next = root.join("next");
    crate::remove(&next)?;
    symlink(target, &next)?;
    fs::rename(next, root.join("current"))?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

async fn restart(services: &[(String, &str)], root: &Path) -> Result<()> {
    for (unit, bin) in services {
        systemctl(&["restart", unit]).await?;
        sleep(Duration::from_secs(2)).await;
        let pid = systemctl(&["show", unit, "-p", "MainPID", "--value"])
            .await?
            .parse::<u32>()?;
        ensure!(
            pid > 0
                && fs::read_link(format!("/proc/{pid}/exe"))?
                    == root.join("current").join(bin).canonicalize()?,
            "wrong executable for {unit}"
        );
        println!("verified {unit}");
    }
    Ok(())
}

impl Agent {
    pub async fn sync_host(&self, revision: &str) -> Result<()> {
        ensure!(valid_hash(revision), "expected full revision");
        let root = Path::new("/usr/local/lib/forged-host");
        let lock = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(root.join("upgrade.lock"))?;
        lock.try_lock().context("another host upgrade is running")?;
        let previous = fs::read_link(root.join("current"))
            .context("initialize managed host binaries first")?;
        let snapshot = self.api.snapshot().await?;
        let run = snapshot
            .backend
            .as_ref()
            .context("missing backend pipeline")?;
        ensure!(
            run.commit_sha == revision && self.container().await?.deployed() == Some(revision),
            "wait for verified server deployment"
        );
        let work = self
            .prepare(&snapshot, run, true)
            .await?
            .context("unapproved host release")?;
        let staging = tempfile::tempdir_in(root)?;
        for bin in ["forged-runner", "forged-agent"] {
            let path = staging.path().join(bin);
            fs::copy(work.path().join(bin), &path)?;
            fs::File::open(&path)?.sync_all()?;
            let output = Command::new(path).arg("--version").output().await?;
            ensure!(
                output.status.success()
                    && String::from_utf8(output.stdout)?.trim() == format!("{bin} {revision}"),
                "wrong {bin} version"
            );
        }
        fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o755))?;
        let units = systemctl(&[
            "list-units",
            "--no-legend",
            "--plain",
            "--state=running",
            "forged-runner@*.service",
        ])
        .await?;
        let mut services: Vec<_> = units
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(|unit| (unit.to_owned(), "forged-runner"))
            .collect();
        services.push(("forged-agent.service".to_owned(), "forged-agent"));
        for (unit, bin) in &services {
            let pid = systemctl(&["show", unit, "-p", "MainPID", "--value"])
                .await?
                .parse::<u32>()?;
            ensure!(
                pid > 0
                    && fs::read_link(format!("/proc/{pid}/exe"))?
                        == root.join("current").join(bin).canonicalize()?,
                "unmanaged unit {unit}"
            );
        }
        let current = self.container().await?;
        ensure!(
            current.deployed() == Some(revision) && self.api.snapshot().await? == snapshot,
            "release changed"
        );
        let mut guard = docker::drain(&current.id)
            .await?
            .context("CI busy, retry after jobs drain")?;
        let destination = root.join(revision);
        if previous == Path::new(revision) {
            return Ok(());
        }
        if destination.exists() {
            for bin in ["forged-runner", "forged-agent"] {
                ensure!(
                    fs::read(destination.join(bin))? == fs::read(staging.path().join(bin))?,
                    "existing release differs"
                );
            }
        } else {
            fs::rename(staging.path(), &destination)?;
        }
        ensure!(guard.try_wait()?.is_none(), "lost CI admission lock");
        activate(root, Path::new(revision))?;
        let result = async {
            restart(&services, root).await?;
            ensure!(self.api.ready().await, "server not ready after upgrade");
            self.api.verify_home(&self.web).await
        }
        .await;
        if let Err(error) = result {
            activate(root, &previous)?;
            restart(&services, root)
                .await
                .context("host rollback failed")?;
            return Err(error.context("previous host version restored"));
        }
        Ok(())
    }
}
