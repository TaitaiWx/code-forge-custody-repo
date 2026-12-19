use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use forged_runner::{KubernetesConfig, Runner, RunnerConfig};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

struct Args {
    executor: String,
    kubernetes: Option<KubernetesConfig>,
    server: String,
    token_file: String,
    work_dir: PathBuf,
    job_api_url: String,
    allowed_registries: String,
    network_mode: String,
    service_port_bind: String,
    require_image_digest: bool,
    shutdown_grace: Duration,
    concurrency: usize,
    once: bool,
    version: bool,
}

const HELP: &str = "Usage: forged-runner [options]
  --executor MODE               docker (default), kubernetes, shell, ssh or cocoon (FORGED_RUNNER_EXECUTOR)
  Platform runners use FORGED_RUNNER_OS and FORGED_RUNNER_ARCH (auto for shell).
  Host shell and SSH require FORGED_RUNNER_TRUSTED_REPO_ID.
  SSH uses FORGED_RUNNER_SSH_HOST. Cocoon uses FORGED_RUNNER_TEMPLATE.
  --kubernetes-namespace NAME   Required job namespace (FORGED_RUNNER_KUBERNETES_NAMESPACE)
  --kubernetes-cpu-millis N     CPU per container in millicores (default 2000)
  --kubernetes-memory-mib N     Memory per container in MiB (default 2048)
  --kubernetes-storage-mib N    Ephemeral storage per container in MiB (default 8192)
  --server URL                  Forge URL (FORGED_RUNNER_URL)
  --token-file PATH             Runner registration token file (FORGED_RUNNER_TOKEN_FILE)
  --work-dir PATH               Parent directory for per-job working copies (default: system temp directory)
  --job-api-url URL              Forge URL reachable from job containers
  --allowed-registries HOSTS    Comma-separated registry hosts (FORGED_RUNNER_ALLOWED_REGISTRIES)
  --network-mode MODE           bridge (default) or isolated (FORGED_RUNNER_NETWORK_MODE)
  --service-port-bind IP        Host address for trusted workloads for service ports (FORGED_RUNNER_SERVICE_PORT_BIND)
  --require-image-digest        Require SHA-256 digests for job and service images
  --shutdown-grace DURATION     Time to let an active job finish after shutdown
  --concurrency N               Concurrent jobs per Runner (default 1, maximum 64)
  --once                        Poll once and exit after any assigned job
  --version                     Print the runner version
  -h, --help                    Show this help";

impl Args {
    fn parse() -> Result<Option<Self>> {
        let mut args = Args {
            executor: env::var("FORGED_RUNNER_EXECUTOR").unwrap_or_else(|_| "docker".into()),
            kubernetes: env::var("FORGED_RUNNER_KUBERNETES_NAMESPACE")
                .ok()
                .map(|namespace| KubernetesConfig {
                    namespace,
                    ..Default::default()
                }),
            server: env::var("FORGED_RUNNER_URL").unwrap_or_default(),
            token_file: env::var("FORGED_RUNNER_TOKEN_FILE").unwrap_or_default(),
            work_dir: env::temp_dir(),
            job_api_url: String::new(),
            allowed_registries: env::var("FORGED_RUNNER_ALLOWED_REGISTRIES").unwrap_or_default(),
            network_mode: env::var("FORGED_RUNNER_NETWORK_MODE").unwrap_or_default(),
            service_port_bind: env::var("FORGED_RUNNER_SERVICE_PORT_BIND").unwrap_or_default(),
            require_image_digest: false,
            shutdown_grace: Duration::ZERO,
            concurrency: 1,
            once: false,
            version: false,
        };
        let mut values = env::args().skip(1);
        while let Some(raw) = values.next() {
            if raw == "--" {
                if values.next().is_some() && !args.version {
                    bail!("unexpected arguments");
                }
                break;
            }
            let Some(flag) = raw.strip_prefix("--").or_else(|| raw.strip_prefix('-')) else {
                if !args.version {
                    bail!("unexpected arguments");
                }
                break;
            };
            let (name, inline) = flag
                .split_once('=')
                .map_or((flag, None), |(key, value)| (key, Some(value)));
            let mut value = || {
                inline
                    .map(str::to_owned)
                    .or_else(|| values.next())
                    .with_context(|| format!("flag needs an argument: -{name}"))
            };
            match name {
                "h" | "help" => {
                    println!("{HELP}");
                    return Ok(None);
                }
                "executor" => args.executor = value()?,
                "kubernetes-namespace" => {
                    args.kubernetes.get_or_insert_default().namespace = value()?
                }
                "kubernetes-cpu-millis" => {
                    args.kubernetes.get_or_insert_default().cpu_millis =
                        value()?.parse().context("invalid Kubernetes CPU limit")?
                }
                "kubernetes-memory-mib" => {
                    args.kubernetes.get_or_insert_default().memory_mib = value()?
                        .parse()
                        .context("invalid Kubernetes memory limit")?
                }
                "kubernetes-storage-mib" => {
                    args.kubernetes.get_or_insert_default().storage_mib = value()?
                        .parse()
                        .context("invalid Kubernetes storage limit")?
                }
                "server" => args.server = value()?,
                "token-file" => args.token_file = value()?,
                "work-dir" => args.work_dir = PathBuf::from(value()?),
                "job-api-url" => args.job_api_url = value()?,
                "allowed-registries" => args.allowed_registries = value()?,
                "network-mode" => args.network_mode = value()?,
                "service-port-bind" => args.service_port_bind = value()?,
                "shutdown-grace" => args.shutdown_grace = parse_duration(&value()?)?,
                "require-image-digest" => args.require_image_digest = parse_bool(inline)?,
                "concurrency" => {
                    args.concurrency = value()?.parse().context("invalid concurrency")?
                }
                "once" => args.once = parse_bool(inline)?,
                "version" => args.version = parse_bool(inline)?,
                _ => bail!("flag provided but not defined: -{name}"),
            }
        }
        if !(1..=64).contains(&args.concurrency) || (args.once && args.concurrency != 1) {
            bail!("concurrency must be 1..=64 and --once requires concurrency 1");
        }
        Ok(Some(args))
    }
}

fn parse_bool(raw: Option<&str>) -> Result<bool> {
    match raw {
        None | Some("1" | "t" | "T" | "true" | "True" | "TRUE") => Ok(true),
        Some("0" | "f" | "F" | "false" | "False" | "FALSE") => Ok(false),
        Some(value) => bail!("invalid boolean value {value:?}"),
    }
}

fn parse_duration(value: &str) -> Result<Duration> {
    use std::sync::LazyLock;

    static PART: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^([0-9]+(?:\.[0-9]*)?|\.[0-9]+)(ns|us|µs|μs|ms|s|m|h)").unwrap()
    });

    let negative = value.starts_with('-');
    let mut rest = value.strip_prefix(['-', '+']).unwrap_or(value);
    if rest == "0" {
        return Ok(Duration::ZERO);
    }
    if rest.is_empty() {
        bail!("invalid shutdown grace duration");
    }
    let mut total = Duration::ZERO;
    while !rest.is_empty() {
        let part = PART
            .captures(rest)
            .context("invalid shutdown grace duration")?;
        let multiplier = match &part[2] {
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            "ms" => 1e-3,
            "us" | "µs" | "μs" => 1e-6,
            "ns" => 1e-9,
            _ => unreachable!(),
        };
        let seconds = part[1].parse::<f64>()? * multiplier;
        let exceeds_range = seconds > 86_400.0 || (negative && seconds >= 1e-9);
        if exceeds_range {
            bail!("shutdown grace must be between zero and 24 hours");
        }
        total += Duration::from_nanos((seconds * 1e9) as u64);
        rest = &rest[part[0].len()..];
    }
    if total > Duration::from_secs(86_400) {
        bail!("shutdown grace must be between zero and 24 hours");
    }
    Ok(total)
}

async fn run() -> Result<()> {
    let Some(args) = Args::parse()? else {
        return Ok(());
    };
    if args.version {
        println!(
            "forged-runner {}",
            option_env!("FORGED_VERSION").unwrap_or("dev")
        );
        return Ok(());
    }

    let token = if args.token_file.is_empty() {
        env::var("FORGED_RUNNER_TOKEN").unwrap_or_default()
    } else {
        fs::read_to_string(args.token_file).context("read token file")?
    };
    let config = RunnerConfig {
        server: args.server,
        work_dir: args.work_dir,
        job_api_url: args.job_api_url,
        allowed_registries: args.allowed_registries,
        network_mode: args.network_mode,
        service_port_bind: args.service_port_bind,
        require_image_digest: args.require_image_digest,
        shutdown_grace: args.shutdown_grace,
    };
    let worker = match args.executor.as_str() {
        mode if mode != "kubernetes" && args.kubernetes.is_some() => {
            bail!("Kubernetes options require --executor kubernetes")
        }
        "docker" => Runner::external(config, &token)?,
        "kubernetes" => Runner::kubernetes(config, &token, args.kubernetes.unwrap_or_default())?,
        mode @ ("shell" | "ssh" | "cocoon") => Runner::platform(config, &token, mode)?,
        _ => bail!("unknown executor"),
    };
    let mut sigterm = signal(SignalKind::terminate())?;
    let shutdown = CancellationToken::new();
    let signal_token = shutdown.clone();
    let signal_task = tokio::spawn(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
        signal_token.cancel();
    });

    let result = worker
        .run_pool(&shutdown, args.once, args.concurrency)
        .await;
    signal_task.abort();
    result
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("forged-runner: {error:#}");
        std::process::exit(1);
    }
}
