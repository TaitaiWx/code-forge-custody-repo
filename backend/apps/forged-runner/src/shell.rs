use std::{
    env, io,
    num::NonZeroI32,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

use crate::{client::Values, steps, worker::JobLogger};

pub(super) struct ShellJob {
    leader: Child,
    group: Option<NonZeroI32>,
    workspace: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
}

impl ShellJob {
    pub(super) async fn start(directory: &Path, workspace: &Path) -> Result<Self> {
        let workspace = tokio::fs::canonicalize(workspace).await?;
        let home = directory.join("home");
        let tmp = directory.join("tmp");
        tokio::fs::create_dir(&home)
            .await
            .context("create shell job home")?;
        tokio::fs::create_dir(&tmp)
            .await
            .context("create shell job temporary directory")?;

        // The leader holds the process group across steps so a foreground
        // command can exit while services in the job continue to run.
        let leader = Command::new("/bin/sh")
            .args(["-c", "IFS= read -r unused"])
            .env_clear()
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .context("create shell job process group")?;
        let group = leader
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(NonZeroI32::new)
            .context("shell job process group unavailable")?;
        Ok(Self {
            leader,
            group: Some(group),
            workspace,
            home,
            tmp,
        })
    }

    pub(super) fn home(&self) -> &Path {
        &self.home
    }

    pub(super) async fn run_step(
        &self,
        directory: &Path,
        shell: &str,
        script: &str,
        env: &Values,
        logger: &mut JobLogger<'_>,
    ) -> Result<i32> {
        let directory = tokio::fs::canonicalize(self.workspace.join(directory))
            .await
            .context("resolve shell step working directory")?;
        ensure!(
            directory.starts_with(&self.workspace),
            "step working directory must be within the checkout"
        );
        let executable = match shell {
            "bash" => {
                if Path::new("/bin/bash").is_file() {
                    "/bin/bash"
                } else {
                    "/usr/bin/bash"
                }
            }
            _ => "/bin/sh",
        };
        let group = self.group.context("shell job has already stopped")?;
        let mut command = Command::new(executable);
        command
            .args(["-eu", "-s"])
            .current_dir(directory)
            .process_group(group.get())
            .env_clear()
            .env(
                "PATH",
                env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", &self.home)
            .env("TMPDIR", &self.tmp)
            .envs(env);
        steps::process_step(command, script, logger, true)
            .await
            .context("host shell job step")
    }

    pub(super) async fn finish(mut self) -> Result<()> {
        self.signal_group()
            .context("stop shell job process group")?;
        timeout(Duration::from_secs(5), self.leader.wait())
            .await
            .context("shell job group cleanup timed out")?
            .context("reap shell job group leader")?;
        Ok(())
    }

    fn signal_group(&mut self) -> io::Result<()> {
        let Some(group) = self.group else {
            return Ok(());
        };
        // The group ID comes from our unreaped child, never the job payload.
        if unsafe { libc::kill(-group.get(), libc::SIGKILL) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        self.group = None;
        Ok(())
    }
}

impl Drop for ShellJob {
    fn drop(&mut self) {
        if let Err(error) = self.signal_group() {
            eprintln!("shell job process cleanup failed: {error}");
        }
    }
}
