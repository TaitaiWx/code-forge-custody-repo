mod artifact;
mod deploy;
mod docker;
mod host;
mod release;
mod supervisor;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use reqwest::{Client, redirect::Policy};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::Mutex,
    time::{sleep, timeout},
};

const INTERVAL: Duration = Duration::from_secs(5);
const WEB_MOUNT: &str = "/srv/forged-web";

#[derive(Parser)]
#[command(version=option_env!("FORGED_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")), about="Supervise and deploy a Forge CI host")]
struct Config {
    #[arg(long, env = "FORGED_UPDATE_SERVICE", default_value = "forged")]
    service: String,
    #[arg(long, env = "FORGED_UPDATE_HTTP_PORT", default_value_t = 18080)]
    http_port: u16,
    #[arg(long, env = "FORGED_UPDATE_SSH_PORT", default_value_t = 12222)]
    ssh_port: u16,
    #[arg(long, env = "FORGED_UPDATE_OWNER", default_value = "admin")]
    owner: String,
    #[arg(
        long,
        env = "FORGED_UPDATE_REPOSITORY",
        default_value = "code-forge-custody-repo"
    )]
    repository: String,
    #[arg(long, env = "STATE_DIRECTORY")]
    state: PathBuf,
    /// Validate credentials, deployment inputs and the live installation without changing it.
    #[arg(long)]
    check: bool,
    /// Install a verified backend revision into the managed host release directory.
    #[arg(long, conflicts_with = "check", value_name = "COMMIT")]
    sync_host: Option<String>,
    /// Mount the operator-provisioned read-only backup key on the next rollout.
    #[arg(long, env = "FORGED_ENCRYPT_BACKUPS")]
    encrypt_backups: bool,
}

struct Agent {
    config: Config,
    api: release::Api,
    docker: docker::Docker,
    web: PathBuf,
    transition: Mutex<()>,
}

fn valid_hash(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn save(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("missing state directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    }
}

impl Agent {
    async fn new(config: Config) -> Result<Self> {
        let name = &config.service;
        ensure!(
            (1..=48).contains(&name.len())
                && !name.starts_with('-')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid service name"
        );
        ensure!(
            config.http_port > 0 && config.ssh_port > 0 && config.ssh_port != config.http_port,
            "invalid ports"
        );
        ensure!(
            config.state.is_absolute() && config.state.is_dir(),
            "expected an absolute state directory"
        );
        for part in [&config.owner, &config.repository] {
            ensure!(
                !matches!(part.as_str(), "" | "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                "invalid repository"
            );
        }
        let token = fs::read_to_string(
            PathBuf::from(
                env::var_os("CREDENTIALS_DIRECTORY").context("missing systemd credentials")?,
            )
            .join("forge-token"),
        )?;
        ensure!(!token.trim().is_empty(), "empty Forge credential");
        let api = release::Api::new(&config, token.trim())?;
        let docker = docker::Docker::connect().await?;
        let web = config.state.join("web");
        Ok(Self {
            config,
            api,
            docker,
            web,
            transition: Mutex::new(()),
        })
    }

    async fn run(self: Arc<Self>) -> Result<()> {
        let mut term = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        self.recover().await?;
        let mut health = supervisor::Health::load()?;
        self.supervise(&mut health).await?;
        let current = self.container().await?;
        current.options(&self.config, &self.web)?;
        self.wait_ready(&current.id).await?;
        supervisor::notify(b"READY=1\nWATCHDOG=1")?;
        let mut worker = tokio::spawn(self.clone().updates());
        loop {
            tokio::select! {
                _ = term.recv() => break,
                _ = interrupt.recv() => break,
                result = &mut worker => return result.context("update worker failed")?,
                _ = sleep(INTERVAL) => {}
            }
            if let Ok(_guard) = self.transition.try_lock()
                && let Err(error) = self.supervise(&mut health).await
            {
                eprintln!("health check: {error:#}");
            }
            supervisor::notify(b"WATCHDOG=1")?;
        }
        supervisor::notify(b"STOPPING=1")?;
        let _guard = self.transition.lock().await;
        worker.abort();
        let _ = worker.await;
        self.recover().await?;
        let current = self.container().await?;
        supervisor::Health::planned_stop()?;
        if current.running {
            docker::stop(&current.id).await?;
        }
        Ok(())
    }

    async fn updates(self: Arc<Self>) -> Result<()> {
        loop {
            match timeout(Duration::from_secs(600), self.update()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("update: {e:#}"),
                Err(_) => anyhow::bail!("update deadline exceeded"),
            }
            ensure!(
                !self.transaction_path().try_exists()?,
                "unfinished deployment requires recovery"
            );
            sleep(INTERVAL).await;
        }
    }
}

fn client() -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(4))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let config = Config::parse();
    let agent = Arc::new(Agent::new(config).await?);
    if let Some(revision) = &agent.config.sync_host {
        return agent.sync_host(revision).await;
    }
    if agent.config.check {
        return agent.check().await;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(agent.config.state.join("container.lock"))?;
    lock.try_lock()
        .context("another agent holds the container lock")?;
    agent.run().await
}
