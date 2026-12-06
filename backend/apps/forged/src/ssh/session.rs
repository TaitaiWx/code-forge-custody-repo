use std::{collections::HashMap, net::IpAddr, sync::Arc, time::Duration};

use forged_git::{GitProtocol, SshReceiveCredential};
use forged_store::Identity;
use russh::{
    Channel, ChannelId, ChannelReadHalf, ChannelWriteHalf, Pty,
    keys::{Algorithm, Certificate, HashAlg},
    server::{Auth, ChannelOpenHandle, Handler, Msg, PublicKeyOffer, Session, VerifiedPublicKey},
};
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};
use tokio_util::sync::CancellationToken;

use super::{
    CLOSE_TIMEOUT,
    certificate::{CertificatePolicy, allows_principal, certificate_fingerprint},
    command::{GitCommand, bridge, finish, recheck_key},
    listener::ServerState,
};

const MAX_CHANNELS_PER_CONNECTION: usize = 8;
const COMMAND_SETUP_TIMEOUT: Duration = Duration::from_secs(45);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3600);

struct KeyIdentity {
    fingerprint: String,
    user_id: i64,
    certificate: Option<CertificatePolicy>,
}

impl KeyIdentity {
    fn credential(&self) -> SshReceiveCredential<'_> {
        SshReceiveCredential {
            fingerprint: &self.fingerprint,
            validity: self.certificate.as_ref().map(|policy| policy.validity),
        }
    }
}

enum GitChannel {
    Pending {
        output: ChannelWriteHalf<Msg>,
        start: oneshot::Sender<()>,
        input: JoinHandle<Option<ChannelReadHalf>>,
        protocol: Option<GitProtocol>,
    },
    Running(CancellationToken),
}

pub(super) struct Connection {
    state: Arc<ServerState>,
    peer: IpAddr,
    identity: Option<Arc<KeyIdentity>>,
    channels: HashMap<ChannelId, GitChannel>,
    authenticated: Option<oneshot::Sender<()>>,
    stop: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Connection {
    pub(super) fn new(
        state: Arc<ServerState>,
        peer: IpAddr,
        stop: CancellationToken,
        authenticated: oneshot::Sender<()>,
    ) -> Self {
        Self {
            identity: None,
            peer,
            channels: HashMap::new(),
            authenticated: Some(authenticated),
            state,
            stop,
        }
    }

    fn close_pending(&mut self, id: ChannelId, session: &mut Session) -> Result<(), russh::Error> {
        if matches!(self.channels.get(&id), Some(GitChannel::Pending { .. })) {
            self.channels.remove(&id);
            session.close(id)?;
        }
        Ok(())
    }

    async fn active_account(&self, fingerprint: &str) -> Option<Identity> {
        match self.state.store.identity_for_ssh_key(fingerprint).await {
            Ok(identity) => identity,
            Err(error) => {
                eprintln!("SSH authentication unavailable: {error:#}");
                None
            }
        }
    }
}

impl Handler for Connection {
    type Error = russh::Error;

    async fn auth_publickey_offered(
        &mut self,
        _: &str,
        key: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        // Russh presents the subject key during a certificate offer. The
        // verified-auth handlers check the registered key or full certificate.
        Ok(if matches!(key.algorithm, Algorithm::Rsa { hash: None }) {
            Auth::reject()
        } else {
            Auth::Accept
        })
    }

    async fn auth_publickey(
        &mut self,
        _: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if matches!(key.algorithm, Algorithm::Rsa { hash: None }) {
            return Ok(Auth::reject());
        }
        let fingerprint = key.public_key.fingerprint(HashAlg::Sha256).to_string();
        let Some(actor) = self.active_account(&fingerprint).await else {
            return Ok(Auth::reject());
        };
        self.identity = Some(Arc::new(KeyIdentity {
            fingerprint,
            user_id: actor.id,
            certificate: None,
        }));
        Ok(Auth::Accept)
    }

    async fn auth_openssh_certificate(
        &mut self,
        user: &str,
        certificate: &Certificate,
    ) -> Result<Auth, Self::Error> {
        // Russh has already checked the issuer signature and private key proof.
        let Ok(policy) = CertificatePolicy::read(certificate) else {
            return Ok(Auth::reject());
        };
        if !policy.allows_peer(self.peer) {
            return Ok(Auth::reject());
        }
        let Ok(fingerprint) = certificate_fingerprint(certificate) else {
            return Ok(Auth::reject());
        };
        let Some(actor) = self.active_account(&fingerprint).await else {
            return Ok(Auth::reject());
        };
        if !allows_principal(certificate, user, &actor.username) || !policy.validity.is_current() {
            return Ok(Auth::reject());
        }
        self.identity = Some(Arc::new(KeyIdentity {
            fingerprint,
            user_id: actor.id,
            certificate: Some(policy),
        }));
        Ok(Auth::Accept)
    }

    async fn auth_succeeded(&mut self, _: &mut Session) -> Result<(), Self::Error> {
        if let Some(notify) = self.authenticated.take() {
            let _ = notify.send(());
        }
        if let Some(identity) = &self.identity {
            let update = self
                .state
                .store
                .record_ssh_key_use(&identity.fingerprint, identity.user_id);
            if let Ok(Err(error)) = timeout(Duration::from_secs(1), update).await {
                eprintln!("SSH key usage update unavailable: {error:#}");
            }
        }
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.identity.is_some()
            && !self.stop.is_cancelled()
            && self.channels.len() < MAX_CHANNELS_PER_CONNECTION
        {
            let id = channel.id();
            let (mut input, output) = channel.split();
            let (start, mut handoff) = oneshot::channel();
            let stop = self.stop.clone();
            // Russh queues requests before invoking the handler. Drain them
            // until exec so pre-exec metadata cannot block the SSH session.
            let input = self.state.transfers.spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => return None,
                        ready = &mut handoff => return ready.ok().map(|()| input),
                        message = input.wait() => { message?; }
                    }
                }
            });
            self.channels.insert(
                id,
                GitChannel::Pending {
                    output,
                    start,
                    input,
                    protocol: None,
                },
            );
            reply.accept().await;
        }
        Ok(())
    }

    async fn env_request(
        &mut self,
        id: ChannelId,
        name: &str,
        value: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let protocol = match (name, value) {
            ("GIT_PROTOCOL", "version=0") => GitProtocol::V0,
            ("GIT_PROTOCOL", "version=1") => GitProtocol::V1,
            ("GIT_PROTOCOL", "version=2") => GitProtocol::V2,
            _ => return session.channel_failure(id),
        };
        if let Some(GitChannel::Pending {
            protocol: value, ..
        }) = self.channels.get_mut(&id)
        {
            *value = Some(protocol);
            session.channel_success(id)
        } else {
            session.channel_failure(id)
        }
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let (Some(identity), Some(GitChannel::Pending { .. })) =
            (&self.identity, self.channels.get(&id))
        else {
            return session.channel_failure(id);
        };
        let Some(command) = GitCommand::parse(data) else {
            session.channel_failure(id)?;
            return self.close_pending(id, session);
        };
        if identity
            .certificate
            .as_ref()
            .and_then(|policy| policy.forced_command.as_ref())
            .is_some_and(|required| *required != command)
        {
            session.channel_failure(id)?;
            return self.close_pending(id, session);
        }
        let Ok(slot) = self.state.commands.clone().try_acquire_owned() else {
            session.channel_failure(id)?;
            return self.close_pending(id, session);
        };
        let Some(GitChannel::Pending {
            output,
            start,
            input,
            protocol,
        }) = self.channels.remove(&id)
        else {
            return session.channel_failure(id);
        };
        if start.send(()).is_err() {
            session.channel_failure(id)?;
            return session.close(id);
        }
        let stop = self.stop.child_token();
        self.channels.insert(id, GitChannel::Running(stop.clone()));
        session.channel_success(id)?;
        let state = self.state.clone();
        let identity = identity.clone();
        let handle = session.handle();
        self.state.transfers.spawn(async move {
            let _slot = slot;
            let run = async {
                let input = input.await.ok().flatten().ok_or("Git SSH channel closed")?;
                let setup = async {
                    let credential = identity.credential();
                    let actor = recheck_key(&state.store, credential, identity.user_id)
                        .await
                        .map_err(|error| error.message())?;
                    command
                        .spawn(&state.receive, &state.store, &actor, credential, protocol)
                        .await
                        .map_err(|error| error.message())
                };
                let git = timeout(COMMAND_SETUP_TIMEOUT, setup)
                    .await
                    .map_err(|_| "Git command setup timed out")??;
                bridge(input, &output, git)
                    .await
                    .map_err(|_| "Git transport ended unexpectedly")
            };
            let (status, message) = tokio::select! {
                _ = stop.cancelled() => return,
                result = timeout(COMMAND_TIMEOUT, run) => match result {
                    Ok(Ok(status)) => (status, None),
                    Ok(Err(message)) => (1, Some(message)),
                    Err(_) => (1, Some("Git command timed out")),
                },
            };
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = timeout(CLOSE_TIMEOUT, finish(&output, &handle, status, message)) => {},
            }
        });
        Ok(())
    }

    async fn channel_close(&mut self, id: ChannelId, _: &mut Session) -> Result<(), Self::Error> {
        if let Some(GitChannel::Running(stop)) = self.channels.remove(&id) {
            stop.cancel();
        }
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.close_pending(id, session)
    }

    async fn data(
        &mut self,
        id: ChannelId,
        _: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.close_pending(id, session)
    }

    async fn extended_data(
        &mut self,
        id: ChannelId,
        _: u32,
        _: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.close_pending(id, session)
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(id)?;
        self.close_pending(id, session)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        _: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(id)
    }

    async fn pty_request(
        &mut self,
        id: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(id)
    }
}
