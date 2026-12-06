use std::{fs, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use russh::{
    Channel, ChannelId,
    keys::{
        PrivateKey, PublicKey,
        ssh_key::private::{Ed25519Keypair, KeypairData},
    },
    server::{
        self, Auth, ChannelOpenHandle, Handler, Msg, PublicKeyOffer, Server, Session,
        VerifiedPublicKey,
    },
};
use thirtysftp::server::{LocalFs, ServerConfig, serve};

#[derive(Args)]
pub(super) struct Options {
    #[arg(long, default_value = "127.0.0.1:2022")]
    addr: SocketAddr,
    #[arg(long)]
    root: PathBuf,
    #[arg(long, default_value = "backup")]
    user: String,
    #[arg(long)]
    password: Option<String>,
    #[arg(long)]
    authorized_key: Option<PathBuf>,
    #[arg(long)]
    host_key_out: Option<PathBuf>,
}

struct Fixture {
    files: Arc<LocalFs>,
    user: String,
    password: Option<String>,
    authorized_key: Option<PublicKey>,
}

struct SftpServer(Arc<Fixture>);

pub(super) async fn run(options: Options) -> Result<()> {
    let password = options.password.filter(|value| !value.is_empty());
    let authorized_key = options
        .authorized_key
        .as_deref()
        .map(PublicKey::read_openssh_file)
        .transpose()
        .context("read fixture authorized public key")?;
    ensure!(
        password.is_some() || authorized_key.is_some(),
        "fixture requires an SSH key or password"
    );
    fs::create_dir_all(&options.root)?;
    let mut server = SftpServer(Arc::new(Fixture {
        files: Arc::new(LocalFs::new(&options.root)?),
        user: options.user,
        password,
        authorized_key,
    }));

    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|error| anyhow!("generate fixture SSH host key: {error}"))?;
    let key = PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&seed)), "")?;
    if let Some(path) = options.host_key_out {
        fs::write(path, format!("{}\n", key.public_key().to_openssh()?))?;
    }
    let config = Arc::new(server::Config {
        keys: vec![key],
        inactivity_timeout: Some(Duration::from_secs(120)),
        ..Default::default()
    });
    let listener = super::listen(options.addr).await?;
    tokio::select! {
        result = super::shutdown() => result,
        result = server.run_on_socket(config, &listener) => result.context("SFTP fixture listener"),
    }
}

struct Connection {
    fixture: Arc<Fixture>,
    pending: Option<Channel<Msg>>,
}

impl Server for SftpServer {
    type Handler = Connection;

    fn new_client(&mut self, _: Option<SocketAddr>) -> Connection {
        Connection {
            fixture: self.0.clone(),
            pending: None,
        }
    }
}

impl Connection {
    fn check_key(&self, user: &str, key: &PublicKey) -> Auth {
        if user == self.fixture.user
            && self
                .fixture
                .authorized_key
                .as_ref()
                .is_some_and(|authorized| authorized.key_data() == key.key_data())
        {
            Auth::Accept
        } else {
            Auth::reject()
        }
    }
}

impl Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(
            if user == self.fixture.user && self.fixture.password.as_deref() == Some(password) {
                Auth::Accept
            } else {
                Auth::reject()
            },
        )
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        key: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(self.check_key(user, key.public_key))
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(self.check_key(user, key.public_key))
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.pending.is_none() {
            self.pending = Some(channel);
            reply.accept().await;
        }
        Ok(())
    }

    async fn channel_close(&mut self, id: ChannelId, _: &mut Session) -> Result<(), Self::Error> {
        if self
            .pending
            .as_ref()
            .is_some_and(|channel| channel.id() == id)
        {
            self.pending = None;
        }
        Ok(())
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(id)
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        _: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(id)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp"
            || !self
                .pending
                .as_ref()
                .is_some_and(|channel| channel.id() == id)
        {
            return session.channel_failure(id);
        }
        let Some(channel) = self.pending.take() else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        let files = self.fixture.files.clone();
        let handle = session.handle();
        tokio::spawn(async move {
            let (reader, writer) = tokio::io::split(channel.into_stream());
            if let Err(error) = serve(reader, writer, files, ServerConfig::default()).await {
                eprintln!("SFTP fixture connection: {error}");
            }
            let _ = handle.close(id).await;
        });
        Ok(())
    }
}
