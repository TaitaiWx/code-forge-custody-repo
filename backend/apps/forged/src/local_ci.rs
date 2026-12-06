use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::Router;
use forged_runner::{Runner, RunnerConfig};
use forged_store::{RUNNER_TOKEN_PREFIX, RunnerExecutor, Store};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::Config;

const RETRY_DELAY: Duration = Duration::from_secs(10);

pub(crate) struct LocalCi {
    listener: TcpListener,
    router: Router,
    workers: Vec<Runner>,
}

impl LocalCi {
    pub(crate) async fn configure(
        config: &Config,
        store: Store,
        s3: Option<forged_objectstore::S3>,
        uploads: tokio_util::task::TaskTracker,
        http: SocketAddr,
    ) -> Result<Option<Self>> {
        let Some(work_dir) = &config.ci_local_runner_dir else {
            return Ok(None);
        };
        ensure!(
            !config.ci_require_external_runner,
            "local CI requires FORGED_CI_REQUIRE_EXTERNAL_RUNNER=false"
        );

        let (executor, worker_name, credential_file) = if config.ci_docker {
            (RunnerExecutor::Docker, "worker", "runner-token")
        } else {
            (RunnerExecutor::Shell, "shell-worker", "shell-runner-token")
        };
        let work_dir = work_dir.clone();
        let (work_dir, token) =
            tokio::task::spawn_blocking(move || prepare_identity(work_dir, credential_file))
                .await
                .context("prepare local Runner identity")??;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .context("bind private local Runner endpoint")?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let job_api = job_api_url(config, http)?;
        let count = usize::try_from(config.ci_workers).context("invalid local CI worker count")?;
        let mut workers = Vec::new();
        workers
            .try_reserve(count)
            .context("allocate local CI workers")?;
        let registries = env::var("FORGED_RUNNER_ALLOWED_REGISTRIES").unwrap_or_default();
        let network = env::var("FORGED_RUNNER_NETWORK_MODE").unwrap_or_default();
        let service_port_bind = env::var("FORGED_RUNNER_SERVICE_PORT_BIND").unwrap_or_default();
        for slot in 0..count {
            let options = RunnerConfig {
                server: endpoint.clone(),
                work_dir: work_dir.join(format!("{worker_name}-{slot}")),
                job_api_url: job_api.clone(),
                allowed_registries: registries.clone(),
                network_mode: network.clone(),
                service_port_bind: service_port_bind.clone(),
                require_image_digest: false,
                shutdown_grace: Duration::ZERO,
            };
            let worker = if config.ci_docker {
                Runner::local_docker(options, &token)
            } else {
                Runner::local_shell(options, &token)
            };
            workers.push(worker.with_context(|| {
                format!("configure local {} worker {}", executor.as_str(), slot + 1)
            })?);
        }
        let display = if config.ci_docker {
            "Local Docker"
        } else {
            "Host Shell"
        };
        store
            .register_local_runner(&token, display, executor)
            .await?;
        Ok(Some(Self {
            listener,
            router: crate::http::runner::local_router(store, config, s3, uploads, executor),
            workers,
        }))
    }

    pub(crate) async fn run(self, shutdown: CancellationToken) -> Result<()> {
        let stop_workers = shutdown.child_token();
        let mut workers = JoinSet::new();
        for (slot, runner) in self.workers.into_iter().enumerate() {
            let stop = stop_workers.clone();
            workers.spawn(run_worker(slot, runner, stop));
        }
        // Keep the private API running until workers report their final state.
        let stop_http = CancellationToken::new();
        let close = stop_http.clone();
        let mut http = tokio::spawn(async move {
            axum::serve(self.listener, self.router)
                .with_graceful_shutdown(async move { close.cancelled().await })
                .await
        });
        let mut worker_error = None;
        let http_result = tokio::select! {
            biased;
            result = &mut http => Some(result),
            _ = shutdown.cancelled() => None,
            Some(result) = workers.join_next() => {
                worker_error = Some(result.err().map_or_else(
                    || anyhow::anyhow!("local CI worker stopped unexpectedly"),
                    anyhow::Error::from,
                ));
                None
            }
        };
        stop_workers.cancel();
        while let Some(result) = workers.join_next().await {
            if let Err(error) = result {
                worker_error.get_or_insert_with(|| error.into());
            }
        }
        stop_http.cancel();
        let http_result = match http_result {
            Some(result) => result,
            None => http.await,
        };
        http_result
            .context("join private local Runner endpoint")?
            .context("serve private local Runner endpoint")?;
        if let Some(error) = worker_error {
            return Err(error).context("join local CI worker");
        }
        Ok(())
    }
}

async fn run_worker(slot: usize, runner: Runner, stop: CancellationToken) {
    while !stop.is_cancelled() {
        if let Err(error) = runner.run(&stop, false).await {
            eprintln!("local CI worker {}: {error:#}", slot + 1);
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = tokio::time::sleep(RETRY_DELAY) => (),
        }
    }
}

fn job_api_url(config: &Config, address: SocketAddr) -> Result<String> {
    if !config.ci_local_job_api_url.is_empty() {
        return Ok(config.ci_local_job_api_url.clone());
    }
    if config.public_url.is_empty() {
        let port = address.port();
        if config.ci_docker {
            return Ok(format!("http://host.docker.internal:{port}"));
        }
        let ip = address.ip();
        let endpoint = if ip.is_unspecified() {
            if ip.is_ipv6() {
                format!("[::1]:{port}")
            } else {
                format!("127.0.0.1:{port}")
            }
        } else {
            address.to_string()
        };
        return Ok(format!("http://{endpoint}"));
    }
    let mut url = url::Url::parse(&config.public_url).context("parse public URL for local CI")?;
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if config.ci_docker && loopback && url.scheme() == "http" {
        url.set_host(Some("host.docker.internal"))
            .context("set CI container gateway")?;
    }
    Ok(url.into())
}

fn prepare_identity(
    directory: PathBuf,
    credential_file: &str,
) -> Result<(PathBuf, Zeroizing<String>)> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .context("create local CI work directory")?;
    let metadata = fs::symlink_metadata(&directory)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "local CI directory must be owned by the Forge user and protected from other writers"
    );
    let directory = directory.canonicalize()?;
    let path = directory.join(credential_file);
    let token = match read_credential(&path)? {
        Some(token) => token,
        None => {
            let mut entropy = [0u8; 32];
            getrandom::fill(&mut entropy)
                .map_err(|error| anyhow::anyhow!("generate local Runner credential: {error}"))?;
            let token = Zeroizing::new(format!("{RUNNER_TOKEN_PREFIX}{}", hex::encode(entropy)));
            let mut file = tempfile::NamedTempFile::new_in(&directory)?;
            writeln!(file, "{}", token.as_str())?;
            file.as_file().sync_all()?;
            match file.persist_noclobber(&path) {
                Ok(_) => {
                    File::open(&directory)?.sync_all()?;
                    token
                }
                Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                    read_credential(&path)?
                        .context("local Runner credential was removed during setup")?
                }
                Err(error) => return Err(error.error).context("publish local Runner credential"),
            }
        }
    };
    Ok((directory, token))
}

fn read_credential(path: &Path) -> Result<Option<Zeroizing<String>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open local Runner credential"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "local Runner credential must be a private file owned by the Forge user"
    );
    let mut value = Zeroizing::new(String::new());
    file.take(96).read_to_string(&mut value)?;
    let token = value.trim_end_matches('\n');
    ensure!(
        token
            .strip_prefix(RUNNER_TOKEN_PREFIX)
            .is_some_and(|secret| {
                secret.len() == 64 && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
            }),
        "invalid local Runner credential"
    );
    Ok(Some(Zeroizing::new(token.to_owned())))
}
