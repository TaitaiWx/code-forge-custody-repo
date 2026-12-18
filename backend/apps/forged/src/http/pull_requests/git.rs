use std::time::Duration;

use anyhow::{Context, ensure};
use forged_git::ReadRepository;
use tokio::{io::AsyncReadExt, time::timeout};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) async fn git_output(
    git: &ReadRepository,
    args: &[&str],
    limit: u64,
) -> anyhow::Result<(std::process::ExitStatus, Vec<u8>)> {
    timeout(COMMAND_TIMEOUT, async {
        let mut command = git.spawn_read(args).await?;
        let mut output = Vec::new();
        command
            .take_stdout()
            .context("missing Git output")?
            .take(limit + 1)
            .read_to_end(&mut output)
            .await?;
        ensure!(output.len() as u64 <= limit, "Git output exceeded PR limit");
        Ok((command.wait().await?, output))
    })
    .await
    .context("PR Git command timed out")?
}
