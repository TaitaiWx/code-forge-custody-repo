use super::{HISTORY_REF_PREFIX, HistoryStop, SecretHistoryLock, before, ensure_time};
use crate::{
    ReadRepository,
    read_process::command_for_path,
    secret_scan::{SecretFinding, scan_text, valid_object_id},
};
use anyhow::{Context, Result, bail, ensure};
use std::fmt::Write as _;
use std::fs::File;
use std::io;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::time::Instant;

impl ReadRepository {
    pub(super) async fn history_is_shallow(
        &self,
        deadline: Instant,
        lock: &SecretHistoryLock,
    ) -> Result<bool> {
        self.history_git(
            &lock.file,
            deadline,
            &["rev-parse", "--is-shallow-repository"],
            None,
            async |mut stdout| {
                let mut line = Vec::new();
                ensure!(
                    read_line(&mut stdout, &mut line).await?,
                    "missing Git shallowness state"
                );
                require_end(&mut stdout).await?;
                match line.as_slice() {
                    b"true" => Ok(true),
                    b"false" => Ok(false),
                    _ => bail!("invalid Git shallowness state"),
                }
            },
        )
        .await
    }

    pub(super) async fn history_tips(
        &self,
        deadline: Instant,
        lock: &SecretHistoryLock,
        refs: &[&str],
    ) -> Result<Vec<String>> {
        let mut args = vec![
            "for-each-ref",
            "--format=%(objectname)",
            "--sort=objectname",
        ];
        args.extend_from_slice(refs);
        self.history_git(&lock.file, deadline, &args, None, async |mut stdout| {
            let mut tips = Vec::new();
            let mut line = Vec::new();
            while read_line(&mut stdout, &mut line).await? {
                let id = object_id(&line)?;
                if tips.last() != Some(&id) {
                    tips.push(id);
                }
            }
            Ok(tips)
        })
        .await
    }

    pub(super) async fn update_history_refs(
        &self,
        deadline: Instant,
        lock: &SecretHistoryLock,
        tips: &[String],
        pin: bool,
    ) -> Result<()> {
        if tips.is_empty() {
            return Ok(());
        }
        let action = if pin { "create" } else { "delete" };
        self.history_git(
            &lock.file,
            deadline,
            &["update-ref", "--no-deref", "--stdin"],
            Some(HistoryInput::Refs { action, tips }),
            async |mut stdout| require_end(&mut stdout).await,
        )
        .await
    }

    pub(super) async fn history_objects<'a>(
        &self,
        lock: &Arc<File>,
        deadline: Instant,
        ids: &'a [String],
    ) -> Result<Vec<HistoryObject<'a>>> {
        self.history_git(
            lock,
            deadline,
            &["cat-file", "--batch-check"],
            Some(HistoryInput::Ids(ids)),
            async |mut stdout| {
                let mut line = Vec::new();
                let mut objects = Vec::with_capacity(ids.len());
                for id in ids {
                    objects.push(read_object_header(&mut stdout, &mut line, id).await?);
                }
                require_end(&mut stdout).await?;
                Ok(objects)
            },
        )
        .await
    }

    pub(super) async fn inspect_history_objects(
        &self,
        lock: &Arc<File>,
        deadline: Instant,
        objects: &[HistoryObject<'_>],
        finding_limit: Option<usize>,
        findings: &mut Vec<SecretFinding>,
    ) -> Result<()> {
        if objects.is_empty() {
            return Ok(());
        }
        self.history_git(
            lock,
            deadline,
            &["cat-file", "--batch"],
            Some(HistoryInput::Objects(objects)),
            async |mut stdout| {
                let mut line = Vec::new();
                let mut payload = Vec::new();
                for expected in objects {
                    let actual = read_object_header(&mut stdout, &mut line, expected.id).await?;
                    ensure!(
                        actual == *expected,
                        "inconsistent Git history object response"
                    );
                    payload.resize(actual.size as usize, 0);
                    stdout.read_exact(&mut payload).await?;
                    ensure!(
                        stdout.read_u8().await? == b'\n',
                        "invalid Git object delimiter"
                    );
                    ensure_time(deadline)?;
                    if let Some(finding) = scan_text(actual.id, actual.kind, &payload) {
                        findings.push(finding);
                    }
                    ensure_time(deadline)?;
                    if finding_limit.is_some_and(|limit| findings.len() >= limit) {
                        return Err(HistoryStop::Limit.into());
                    }
                }
                require_end(&mut stdout).await
            },
        )
        .await
    }

    pub(super) async fn history_git<T>(
        &self,
        lock: &Arc<File>,
        deadline: Instant,
        args: &[&str],
        input: Option<HistoryInput<'_>>,
        read: impl AsyncFnOnce(BufReader<ChildStdout>) -> Result<T>,
    ) -> Result<T> {
        ensure_time(deadline)?;
        let mut command = command_for_path(&self.path);
        command.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.logAllRefUpdates=false",
        ]);
        command.args(args);
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let check_warnings = matches!(args.first().copied(), Some("for-each-ref" | "rev-list"));
        if check_warnings {
            command.stderr(Stdio::piped());
        }
        let mut process = self.spawn(command)?;
        // The same lease covers a cancelled process until GitProcess reaps it.
        process.hold_publication_lock(Arc::clone(lock));
        let stdout = process
            .take_stdout()
            .context("missing Git history output")?;
        let stdin = process.take_stdin();
        let mut stderr = process.take_stderr();
        let mut warned = false;
        let result = before(deadline, async {
            let (output, _, _) = tokio::try_join!(
                read(BufReader::new(stdout)),
                async {
                    if let Some(input) = input {
                        input
                            .write(stdin.context("missing Git history input")?)
                            .await?;
                    }
                    Ok::<_, anyhow::Error>(())
                },
                async {
                    if let Some(stderr) = &mut stderr {
                        read_warnings(stderr, &mut warned).await?;
                    }
                    Ok::<_, anyhow::Error>(())
                },
            )?;
            ensure!(
                process.wait().await?.success(),
                "Git history command failed"
            );
            Ok(output)
        })
        .await;
        if result.is_err() {
            process.terminate_and_wait().await?;
            match result.as_ref().err().and_then(|error| error.downcast_ref()) {
                Some(HistoryStop::Timeout) => return result,
                Some(HistoryStop::Limit) => {
                    if let Some(stderr) = &mut stderr {
                        // A bounded traversal can close stdout before stderr has drained.
                        read_warnings(stderr, &mut warned).await?;
                    }
                }
                None => {}
            }
        }
        ensure!(
            !warned,
            "Git could not enumerate all history refs or objects"
        );
        result
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct HistoryObject<'a> {
    id: &'a str,
    pub(super) kind: &'static str,
    pub(super) size: u64,
}

async fn read_object_header<'a>(
    reader: &mut BufReader<ChildStdout>,
    line: &mut Vec<u8>,
    id: &'a str,
) -> Result<HistoryObject<'a>> {
    ensure!(
        read_line(reader, line).await?,
        "missing Git history object response"
    );
    let header = std::str::from_utf8(line).context("invalid Git history object response")?;
    let mut fields = header.split_ascii_whitespace();
    let (Some(got), Some(kind), Some(size), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        bail!("invalid Git history object response");
    };
    ensure!(got == id, "unexpected Git history object ID");
    let kind = match kind {
        "tree" => "tree",
        "blob" => "blob",
        "commit" => "commit",
        "tag" => "tag",
        _ => bail!("invalid Git history object kind"),
    };
    let size = size.parse().context("invalid Git history object size")?;
    Ok(HistoryObject { id, kind, size })
}

pub(super) fn object_id(line: &[u8]) -> Result<String> {
    ensure!(valid_object_id(line), "invalid Git history object ID");
    Ok(std::str::from_utf8(line)?.to_owned())
}

pub(super) enum HistoryInput<'a> {
    Ids(&'a [String]),
    Objects(&'a [HistoryObject<'a>]),
    Refs {
        action: &'static str,
        tips: &'a [String],
    },
}

impl HistoryInput<'_> {
    async fn write(self, stdin: ChildStdin) -> Result<()> {
        let mut stdin = BufWriter::new(stdin);
        match self {
            Self::Ids(ids) => {
                for id in ids {
                    stdin.write_all(id.as_bytes()).await?;
                    stdin.write_all(b"\n").await?;
                }
            }
            Self::Objects(objects) => {
                for object in objects {
                    stdin.write_all(object.id.as_bytes()).await?;
                    stdin.write_all(b"\n").await?;
                }
            }
            Self::Refs { action, tips } => {
                let mut line = String::new();
                for tip in tips {
                    line.clear();
                    writeln!(&mut line, "{action} {HISTORY_REF_PREFIX}{tip} {tip}")?;
                    stdin.write_all(line.as_bytes()).await?;
                }
            }
        }
        stdin.flush().await?;
        Ok(())
    }
}

pub(super) async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> Result<bool> {
    line.clear();
    if reader.take(128).read_until(b'\n', line).await? == 0 {
        return Ok(false);
    }
    ensure!(
        line.pop() == Some(b'\n'),
        "invalid Git history response line"
    );
    Ok(true)
}

async fn require_end(reader: &mut BufReader<ChildStdout>) -> Result<()> {
    ensure!(
        reader.fill_buf().await?.is_empty(),
        "extra Git history response data"
    );
    Ok(())
}

async fn read_warnings(
    stderr: &mut tokio::process::ChildStderr,
    warned: &mut bool,
) -> io::Result<()> {
    if !*warned {
        *warned = stderr.read(&mut [0]).await? != 0;
    }
    if *warned {
        tokio::io::copy(stderr, &mut tokio::io::sink()).await?;
    }
    Ok(())
}
