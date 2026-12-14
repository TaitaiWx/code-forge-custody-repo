use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use forged_store::{BackupMirrorAttempt, Store};
use jiff::Timestamp;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

use super::catalog::{BackupFile, mirror_source};

pub(crate) async fn maintain(
    store: &Store,
    backups: &Path,
    targets: &[String],
    stop: &CancellationToken,
) -> Result<()> {
    if targets.is_empty() || stop.is_cancelled() {
        return Ok(());
    }
    let backups = backups.to_owned();
    let Some(source) = tokio::task::spawn_blocking(move || mirror_source(&backups))
        .await
        .context("join preparation of backup mirror files")??
    else {
        return Ok(());
    };
    for target in targets {
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = mirror_target(store, target, &source.files, stop).await
            && !stop.is_cancelled()
        {
            eprintln!("backup mirror could not record its result: {error:#}");
        }
    }
    Ok(())
}

async fn mirror_target(
    store: &Store,
    target: &str,
    files: &[BackupFile],
    stop: &CancellationToken,
) -> Result<()> {
    // A PostgreSQL sidecar is sent first when present. The archive is the
    // last file published so a newly mirrored pair is complete.
    for file in files {
        if stop.is_cancelled() {
            break;
        }
        let id = match store
            .start_backup_mirror(target, &file.name, Timestamp::now())
            .await?
        {
            BackupMirrorAttempt::AlreadySent => continue,
            BackupMirrorAttempt::RetryLater => break,
            BackupMirrorAttempt::Started(id) => id,
        };
        match transfer(target, file, stop).await {
            Ok(()) => store.finish_backup_mirror(id, Ok(file.bytes)).await?,
            Err(error) => {
                if !stop.is_cancelled() {
                    crate::system_observability::metrics::backup_mirror_failed();
                }
                let notes = clean_notes(&format!("{error:#}"));
                eprintln!("backup mirror attempt {id} failed: {notes}");
                store.finish_backup_mirror(id, Err(&notes)).await?;
                break;
            }
        }
    }
    Ok(())
}

async fn transfer(target: &str, file: &BackupFile, stop: &CancellationToken) -> Result<()> {
    let (name, mut command) = mirror_command(target, &file.path)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("start {name}"))?;
    let stderr = child
        .stderr
        .take()
        .context("backup mirror stderr is unavailable")?;
    let upload = async { tokio::try_join!(child.wait(), collect_diagnostics(stderr)) };
    let seconds =
        1800_u64.saturating_add(u64::try_from(file.bytes).unwrap_or_default() / (64 << 10));
    let deadline = Duration::from_secs(seconds.min(24 * 3600));
    let (status, diagnostics) = tokio::select! {
        biased;
        _ = stop.cancelled() => bail!("backup mirror stopped"),
        result = tokio::time::timeout(deadline, upload) => {
            result.context("backup mirror transfer timed out")?
                .with_context(|| format!("wait for {name}"))?
        }
    };
    ensure!(status.success(), "{name} failed ({status}): {diagnostics}");
    Ok(())
}

fn mirror_command(target: &str, source: &Path) -> Result<(&'static str, Command)> {
    let (scheme, destination) = target
        .split_once(':')
        .context("invalid backup mirror destination")?;
    ensure!(
        !destination.is_empty()
            && !destination.starts_with('-')
            && !destination.contains(['\0', '\r', '\n']),
        "invalid backup mirror destination"
    );
    match scheme {
        "rsync" => {
            let mut command = Command::new("rsync");
            command.args(["-az", "--partial-dir=.forged-partial"]);
            // Leave simple destinations compatible with older rsync clients.
            // Remote paths with shell characters require rsync's safe argument mode.
            if destination.contains(':')
                && !destination.starts_with('/')
                && !destination
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"@:/._+-~[]%".contains(&byte))
            {
                command.arg("--protect-args");
            }
            command
                .arg("--")
                .arg(source)
                .arg(format!("{}/", destination.trim_end_matches('/')));
            Ok(("rsync", command))
        }
        "s3" => {
            let mut command = Command::new("aws");
            command
                .args(["s3", "cp", "--only-show-errors"])
                .arg(source)
                .arg(format!("s3://{}/", destination.trim_end_matches('/')));
            Ok(("aws", command))
        }
        _ => bail!("unsupported backup mirror destination scheme"),
    }
}

async fn collect_diagnostics(mut stderr: impl AsyncRead + Unpin) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    (&mut stderr).take(4096).read_to_end(&mut bytes).await?;
    tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
    Ok(clean_notes(&String::from_utf8_lossy(&bytes)))
}

fn clean_notes(notes: &str) -> String {
    notes
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(1024)
        .collect::<String>()
        .trim()
        .to_owned()
}
