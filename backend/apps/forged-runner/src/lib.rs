mod actions;
mod cache;
mod client;
mod conditions;
mod docker;
mod kubernetes;
mod lfs;
pub use lfs::pointer as lfs_pointer;
mod platform;
mod resources;
mod service_options;
mod shell;
mod signing;
mod source;
mod state;
mod steps;
mod worker;
mod workflow;

use std::{
    env,
    fs::DirBuilder,
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use client::{Client, parse_url};
use docker::{DockerExecutor, Policy};
use kubernetes::KubernetesExecutor;
use tokio_util::sync::CancellationToken;
use worker::{Executor, Worker};

pub use actions::is_builtin_action;
pub use conditions::validate_step_condition;
pub use kubernetes::KubernetesConfig;
pub use service_options::ServiceLevel;
pub use workflow::{MAX_WORKFLOW_JOBS, Matrix, RunnerSelector, WorkflowDefinition, WorkflowYaml};

pub struct RunnerConfig {
    pub server: String,
    pub work_dir: PathBuf,
    pub job_api_url: String,
    pub allowed_registries: String,
    pub network_mode: String,
    pub service_port_bind: String,
    pub require_image_digest: bool,
    pub shutdown_grace: Duration,
}

pub struct Runner(Worker);

impl Runner {
    pub fn external(config: RunnerConfig, token: &str) -> Result<Self> {
        Self::docker(config, token, false)
    }

    pub fn kubernetes(
        config: RunnerConfig,
        token: &str,
        cluster: KubernetesConfig,
    ) -> Result<Self> {
        if !config.network_mode.is_empty() || !config.service_port_bind.is_empty() {
            bail!("network-mode and service-port-bind are Docker-only options");
        }
        let policy = Policy::new(
            &config.allowed_registries,
            "",
            config.require_image_digest,
            "",
        )?;
        let executor = KubernetesExecutor::new(cluster, policy)?;
        Self::configure(config, token, false, Executor::Kubernetes(executor))
    }

    pub fn local_docker(config: RunnerConfig, token: &str) -> Result<Self> {
        Self::docker(config, token, true)
    }

    pub fn platform(config: RunnerConfig, token: &str, mode: &str) -> Result<Self> {
        if !config.network_mode.is_empty()
            || !config.service_port_bind.is_empty()
            || !config.allowed_registries.is_empty()
            || config.require_image_digest
        {
            bail!("container policy cannot be applied to a platform executor");
        }
        let platform = platform::Platform::new(mode, &config)?;
        Self::configure(config, token, false, Executor::Platform(Box::new(platform)))
    }

    pub fn local_shell(config: RunnerConfig, token: &str) -> Result<Self> {
        Self::configure(config, token, true, Executor::Shell)
    }

    fn docker(config: RunnerConfig, token: &str, managed: bool) -> Result<Self> {
        let policy = Policy::new(
            &config.allowed_registries,
            &config.network_mode,
            config.require_image_digest,
            &config.service_port_bind,
        )?;
        let executor = Executor::Docker(DockerExecutor {
            cli: find_cli("docker")?,
            idle_networks: Default::default(),
            inspector: Default::default(),
            limits: docker::DockerLimits::from_env()?,
            policy,
        });
        Self::configure(config, token, managed, executor)
    }

    fn configure(
        config: RunnerConfig,
        token: &str,
        managed: bool,
        executor: Executor,
    ) -> Result<Self> {
        let client = Client::new(&config.server, token, managed)?;
        if !config.job_api_url.is_empty() {
            let url = parse_url(&config.job_api_url).context(
                "job-api-url must be an HTTP(S) URL without credentials, query, or fragment",
            )?;
            if !matches!(url.scheme(), "http" | "https") {
                bail!("job-api-url must be an HTTP(S) URL without credentials, query, or fragment");
            }
        }

        Ok(Self(Worker {
            client,
            work_dir: prepare_workdir(config.work_dir)?,
            executor,
            job_api_url: config.job_api_url.trim_end_matches('/').to_owned(),
            shutdown_grace: config.shutdown_grace,
        }))
    }

    pub async fn run(&self, shutdown: &CancellationToken, once: bool) -> Result<()> {
        self.run_pool(shutdown, once, 1).await
    }

    pub async fn run_pool(
        &self,
        shutdown: &CancellationToken,
        once: bool,
        concurrency: usize,
    ) -> Result<()> {
        if !(1..=64).contains(&concurrency)
            || (concurrency != 1 && (once || matches!(self.0.executor, Executor::Shell)))
        {
            bail!("invalid concurrency for this runner mode");
        }
        self.0.run(shutdown, once, concurrency).await
    }
}

fn prepare_workdir(path: PathBuf) -> Result<PathBuf> {
    let path = if path.is_absolute() {
        path
    } else {
        env::current_dir()?.join(path)
    };
    if path.as_os_str().as_encoded_bytes().contains(&b':') {
        bail!("the work directory cannot contain a colon");
    }
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)
        .context("create work directory")?;
    let path = path.canonicalize().context("resolve work directory")?;
    if path.as_os_str().as_encoded_bytes().contains(&b':') {
        bail!("the resolved work directory cannot contain a colon");
    }
    Ok(path)
}

fn find_cli(name: &str) -> Result<PathBuf> {
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join(name);
            if let Ok(info) = candidate.metadata()
                && info.is_file()
                && info.permissions().mode() & 0o111 != 0
            {
                if !candidate.is_absolute() {
                    bail!("the {name} CLI must be on an absolute PATH entry");
                }
                return Ok(candidate);
            }
        }
    }
    bail!("the {name} CLI is required on the runner machine")
}

fn random_hex() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(hex::encode(bytes))
}
