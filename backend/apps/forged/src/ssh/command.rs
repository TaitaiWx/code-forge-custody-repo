use std::{io, time::Duration};

use anyhow::{Context, Result};
use forged_git::{GitProcess, GitProtocol, SshReceiveCredential};
use forged_store::{Identity, Store};
use russh::{
    ChannelReadHalf, ChannelWriteHalf,
    server::{Handle, Msg},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

use crate::{
    git_access::{self, AccessError},
    git_receive::{ReceiveError, ReceiveSettings},
};

const MAX_COMMAND_BYTES: usize = 4096;
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(PartialEq, Eq)]
pub(super) struct GitCommand {
    operation: Operation,
    namespace: String,
    repository: String,
}

#[derive(PartialEq, Eq)]
enum Operation {
    Read,
    Receive,
}

impl GitCommand {
    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_COMMAND_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?.trim_matches([' ', '\t']);
        let (verb, argument) = text.split_once([' ', '\t'])?;
        let operation = match verb {
            "git-upload-pack" => Operation::Read,
            "git-receive-pack" => Operation::Receive,
            _ => return None,
        };
        let path = unquote(argument.trim_start_matches([' ', '\t']))?;
        let path = path.strip_prefix('/').unwrap_or(&path);
        let path = path.strip_suffix(".git").unwrap_or(path);
        let (namespace, repository) = path.rsplit_once('/')?;
        if namespace.is_empty() || repository.is_empty() || path.chars().any(char::is_control) {
            return None;
        }
        Some(Self {
            operation,
            namespace: namespace.into(),
            repository: repository.into(),
        })
    }

    pub(super) async fn spawn(
        self,
        settings: &ReceiveSettings,
        store: &Store,
        actor: &Identity,
        credential: SshReceiveCredential<'_>,
        protocol: Option<GitProtocol>,
    ) -> Result<GitProcess, CommandError> {
        let repository =
            git_access::lookup(store, &self.namespace, &self.repository, Some(actor.id))
                .await
                .map_err(CommandError::Access)?;
        match self.operation {
            Operation::Read => {
                let (_, git) = git_access::open_authorized(
                    store,
                    settings.repositories(),
                    repository,
                    Some(actor.id),
                )
                .await
                .map_err(CommandError::Access)?;
                recheck_key(store, credential, actor.id).await?;
                git.spawn_upload_pack(protocol, forged_git::PackTransport::Ssh)
                    .await
                    .map_err(CommandError::Unavailable)
            }
            Operation::Receive => {
                let prepared = settings
                    .prepare(store, repository, actor)
                    .await
                    .map_err(CommandError::Receive)?;
                recheck_key(store, credential, actor.id).await?;
                settings
                    .spawn(prepared, actor, Some(credential))
                    .await
                    .map_err(CommandError::Unavailable)
            }
        }
    }
}

fn unquote(argument: &str) -> Option<String> {
    let mut path = String::new();
    let mut chars = argument.chars();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            } else {
                path.push(ch);
            }
        } else {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => match chars.next()? {
                    escaped @ ('\'' | '!') => path.push(escaped),
                    _ => return None,
                },
                ch if ch.is_whitespace() => return None,
                ch => path.push(ch),
            }
        }
    }
    quote.is_none().then_some(path)
}

pub(super) async fn recheck_key(
    store: &Store,
    credential: SshReceiveCredential<'_>,
    user_id: i64,
) -> Result<Identity, CommandError> {
    store
        .identity_for_ssh_key(credential.fingerprint)
        .await
        .map_err(CommandError::Unavailable)?
        .filter(|actor| actor.id == user_id && credential.is_current())
        .ok_or(CommandError::Access(AccessError::Unauthenticated))
}

pub(super) enum CommandError {
    Access(AccessError),
    Receive(ReceiveError),
    Unavailable(anyhow::Error),
}

impl CommandError {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Access(AccessError::NotFound) => "repository not found",
            Self::Access(AccessError::Forbidden) => "forbidden",
            Self::Access(AccessError::Unauthenticated) => "SSH key no longer authorized",
            Self::Access(AccessError::Moved) => "repository moved",
            Self::Receive(ReceiveError::Repository(error)) => Self::Access(error).message(),
            Self::Receive(ReceiveError::ReadOnly) => "repository is read-only for this account",
            Self::Receive(ReceiveError::Maintenance) => "Forge is in maintenance mode",
            Self::Receive(ReceiveError::PolicyUnavailable(error)) => {
                eprintln!("SSH receive policy unavailable: {error:#}");
                "push policy unavailable"
            }
            Self::Access(AccessError::Unavailable(error)) | Self::Unavailable(error) => {
                eprintln!("SSH Git command unavailable: {error:#}");
                "Git service unavailable"
            }
        }
    }
}

pub(super) async fn bridge(
    mut remote_input: ChannelReadHalf,
    channel: &ChannelWriteHalf<Msg>,
    mut process: GitProcess,
) -> Result<u32> {
    let mut stdin = process.take_stdin().context("SSH Git stdin unavailable")?;
    let mut stdout = process
        .take_stdout()
        .context("SSH Git stdout unavailable")?;
    let mut stderr = process
        .take_stderr()
        .context("SSH Git stderr unavailable")?;
    let mut stdout_writer = channel.make_writer();
    let mut stderr_writer = channel.make_writer_ext(Some(1));
    let input = async move {
        let mut reader = remote_input.make_reader();
        // Dropping Git's stdin closes the pipe after receiving channel EOF.
        match pipe(&mut reader, &mut stdin).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Err(error) => Err(error),
        }
    };
    let output = async {
        let (_, _, status) = tokio::try_join!(
            pipe(&mut stdout, &mut stdout_writer),
            pipe(&mut stderr, &mut stderr_writer),
            process.wait(),
        )?;
        Ok::<_, io::Error>(u32::try_from(status.code().unwrap_or(1)).unwrap_or(1))
    };
    tokio::pin!(output);
    let status = tokio::select! {
        status = &mut output => status?,
        completed = input => {
            completed?;
            output.await?
        }
    };
    Ok(status)
}

async fn pipe(
    input: &mut (impl AsyncRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    let mut buffer = [0; 32 * 1024];
    loop {
        let len = input.read(&mut buffer).await?;
        if len == 0 {
            return Ok(());
        }
        // If the receiver stops consuming, release the channel reader and
        // the Git process before a full SSH queue can strand the connection.
        timeout(WRITE_STALL_TIMEOUT, output.write_all(&buffer[..len]))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Git SSH write stalled"))??;
    }
}

pub(super) async fn finish(
    channel: &ChannelWriteHalf<Msg>,
    handle: &Handle,
    status: u32,
    message: Option<&'static str>,
) {
    if let Some(message) = message {
        let _ = timeout(
            Duration::from_secs(1),
            channel.extended_data_bytes(1, format!("forged: {message}\n")),
        )
        .await;
    }
    if handle
        .exit_status_request(channel.id(), status)
        .await
        .is_ok()
    {
        let _ = channel.eof().await;
    }
    let _ = channel.close().await;
}
