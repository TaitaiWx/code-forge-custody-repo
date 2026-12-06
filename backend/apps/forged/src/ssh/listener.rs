use std::{
    net::{Shutdown, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use forged_store::Store;
use russh::{MethodKind, MethodSet, server};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, oneshot},
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{Config, git_receive::ReceiveSettings};

use super::{
    CLOSE_TIMEOUT,
    host_key::{self, HostFingerprint},
    session::Connection,
};

const MAX_CONNECTIONS: usize = 256;
const MAX_GIT_COMMANDS: usize = 64;
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Server {
    listener: TcpListener,
    config: Arc<server::Config>,
    state: Arc<ServerState>,
    pub(crate) fingerprint: HostFingerprint,
}

pub(super) struct ServerState {
    pub(super) store: Store,
    pub(super) receive: Arc<ReceiveSettings>,
    pub(super) commands: Arc<Semaphore>,
    pub(super) transfers: TaskTracker,
}

impl Server {
    pub(crate) async fn bind(
        config: &Config,
        store: Store,
        receive: Arc<ReceiveSettings>,
    ) -> Result<Self> {
        let path = config.host_key_path();
        let host_key = tokio::task::spawn_blocking(move || host_key::load_or_create(&path))
            .await
            .context("load Forge SSH host key")??;
        let addr = config.ssh_bind_addr()?;
        let listener = TcpListener::bind(&addr)
            .await
            .with_context(|| format!("listen for SSH on {addr}"))?;
        let fingerprint =
            HostFingerprint::from_key(host_key.public_key(), config.ssh_addr.clone())?;
        let config = Arc::new(server::Config {
            keys: vec![host_key],
            methods: MethodSet::from(&[MethodKind::PublicKey][..]),
            auth_rejection_time_initial: Some(Duration::ZERO),
            keepalive_interval: Some(Duration::from_secs(30)),
            inactivity_timeout: Some(Duration::from_secs(600)),
            max_auth_attempts: 10,
            window_size: 1024 * 1024,
            channel_buffer_size: 32,
            ..Default::default()
        });
        let state = Arc::new(ServerState {
            store,
            receive,
            commands: Arc::new(Semaphore::new(MAX_GIT_COMMANDS)),
            transfers: TaskTracker::new(),
        });
        Ok(Self {
            listener,
            config,
            state,
            fingerprint,
        })
    }

    pub(crate) fn address(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub(crate) async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let connections_shutdown = shutdown.child_token();
        let mut connections = JoinSet::new();
        let result = loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break Ok(()),
                _ = connections.join_next(), if !connections.is_empty() => {},
                incoming = self.listener.accept() => {
                    let (socket, _) = match incoming {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) => break Err(error).context("accept Git SSH connection"),
                    };
                    if connections.len() < MAX_CONNECTIONS {
                        let state = self.state.clone();
                        let config = self.config.clone();
                        let stop = connections_shutdown.child_token();
                        connections.spawn(async move { let _ = connect(socket, config, state, stop).await; });
                    }
                }
            }
        };
        drop(self.listener);
        connections_shutdown.cancel();
        while connections.join_next().await.is_some() {}
        self.state.transfers.close();
        self.state.transfers.wait().await;
        result
    }
}

async fn connect(
    socket: TcpStream,
    config: Arc<server::Config>,
    state: Arc<ServerState>,
    stop: CancellationToken,
) -> Result<()> {
    socket.set_nodelay(true)?;
    let peer = socket.peer_addr()?.ip();
    let socket = socket.into_std()?;
    // A duplicate descriptor lets shutdown wake a session blocked on TCP I/O.
    let interrupt = socket.try_clone()?;
    let socket = TcpStream::from_std(socket)?;
    let deadline = Instant::now() + AUTH_TIMEOUT;
    let (authenticated, wait_for_auth) = oneshot::channel();
    let handler = Connection::new(state, peer, stop.clone(), authenticated);
    let mut session = tokio::select! {
        _ = stop.cancelled() => return Ok(()),
        result = timeout_at(deadline, server::run_stream(config, socket, handler)) => result??,
    };
    let authenticated = tokio::select! {
        _ = stop.cancelled() => false,
        result = &mut session => return Ok(result?),
        accepted = timeout_at(deadline, wait_for_auth) => matches!(accepted, Ok(Ok(()))),
    };
    if authenticated {
        tokio::select! {
            _ = stop.cancelled() => {},
            result = &mut session => return Ok(result?),
        }
    }
    stop.cancel();
    let _ = interrupt.shutdown(Shutdown::Both);
    let _ = timeout(CLOSE_TIMEOUT, session).await;
    Ok(())
}
