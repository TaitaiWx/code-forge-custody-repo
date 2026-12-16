use std::collections::BTreeSet;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use tempfile::Builder;
use tokio::process::Command;
use tokio::time::timeout;

use crate::ServiceLevel;
use crate::cache::Cache;
use crate::client::{Job, Values};
use crate::state::{CLAIM_LABEL, OWNER_LABEL};
use crate::steps::{self, substitute_job, valid_env_name};
use crate::worker::JobLogger;
use crate::workflow::{Plan, Service};

static REGISTRY_HOST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*$").unwrap());
static IMAGE_DIGEST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@sha256:[0-9a-f]{64}$").unwrap());
static SERVICE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]{0,62}$").unwrap());

pub struct Policy {
    allowed_registries: BTreeSet<String>,
    require_digest: bool,
    isolated_network: bool,
    service_port_bind: Option<IpAddr>,
}

impl Policy {
    pub fn new(
        registries: &str,
        network: &str,
        require_digest: bool,
        service_port_bind: &str,
    ) -> Result<Self> {
        let isolated_network = match network {
            "" | "bridge" => false,
            "isolated" => true,
            _ => bail!("network mode must be bridge or isolated"),
        };
        let service_port_bind = match service_port_bind.trim() {
            "" => None,
            value => {
                let ip = value
                    .parse::<IpAddr>()
                    .context("service port bind must be an IP address")?
                    .to_canonical();
                ensure!(
                    !ip.is_unspecified(),
                    "service port publishing requires a specific bind IP"
                );
                Some(ip)
            }
        };
        ensure!(
            !isolated_network || service_port_bind.is_none(),
            "service port publishing requires bridge network mode"
        );
        let mut allowed_registries = BTreeSet::new();
        if !registries.trim().is_empty() {
            for registry in registries.split(',') {
                let registry = registry.trim().to_ascii_lowercase();
                validate_registry(&registry)?;
                allowed_registries.insert(registry);
            }
        }
        Ok(Self {
            allowed_registries,
            require_digest,
            isolated_network,
            service_port_bind,
        })
    }

    pub fn check_job(&self, job: &Job, plan: &Plan) -> Result<()> {
        self.check_image(&job.image).context("job image")?;
        for (name, service) in &plan.services {
            ensure!(
                SERVICE_NAME.is_match(name),
                "service requires a valid DNS name"
            );
            self.service_args(job, service)
                .with_context(|| format!("service {name:?}"))?;
            self.check_image(&service.image)
                .with_context(|| format!("service {name:?} image"))?;
        }
        Ok(())
    }

    fn service_args(&self, job: &Job, service: &Service) -> Result<Vec<String>> {
        let arguments = service.argument_spec()?;
        ensure!(
            arguments.level() as i32 <= job.runner_service_level,
            "service requirements exceed the approved job capabilities, retry after rescheduling in Rust"
        );
        ensure!(
            job.trigger != "merge_queue" || arguments.level() != ServiceLevel::HostPorts,
            "merge queue validation cannot publish service ports"
        );
        arguments.docker_args(self.service_port_bind)
    }

    fn check_image(&self, image: &str) -> Result<()> {
        ensure!(
            !image.is_empty()
                && !image.starts_with('-')
                && !image.contains([' ', '\t', '\r', '\n', '\0']),
            "requires a valid container image"
        );
        if !self.allowed_registries.is_empty() {
            ensure!(
                image.split_once('/').is_some_and(|(registry, _)| {
                    self.allowed_registries
                        .contains(&registry.to_ascii_lowercase())
                }),
                "image must specify an allowed registry explicitly"
            );
        }
        if self.require_digest {
            ensure!(
                IMAGE_DIGEST.is_match(image)
                    && image.bytes().filter(|byte| *byte == b'@').count() == 1,
                "image must be pinned to a SHA-256 digest"
            );
        }
        Ok(())
    }
}

fn validate_registry(registry: &str) -> Result<()> {
    const INVALID: &str = "allowed registries must be hostnames with an optional port";
    let (host, port) = if let Some(ipv6) = registry.strip_prefix('[') {
        let (host, rest) = ipv6.split_once(']').context(INVALID)?;
        ensure!(host.parse::<std::net::Ipv6Addr>().is_ok(), "{INVALID}");
        let port = if rest.is_empty() {
            None
        } else {
            Some(rest.strip_prefix(':').context(INVALID)?)
        };
        (host, port)
    } else {
        let (host, port) = registry
            .split_once(':')
            .map_or((registry, None), |(host, port)| (host, Some(port)));
        ensure!(REGISTRY_HOST.is_match(host), "{INVALID}");
        (host, port)
    };
    ensure!(
        host == "localhost" || registry.contains(['.', ':']),
        "{INVALID}"
    );
    if let Some(port) = port {
        ensure!(
            !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
            "{INVALID}"
        );
        ensure!(
            port.parse::<u16>().is_ok_and(|port| port > 0),
            "allowed registry port must be between 1 and 65535"
        );
    }
    Ok(())
}

pub struct DockerLimits {
    cpus: String,
    memory: String,
}

impl DockerLimits {
    pub fn from_env() -> Result<Self> {
        fn limit(key: &str, default: u32) -> Result<u32> {
            match std::env::var(key) {
                Ok(value) => value.parse().with_context(|| format!("invalid {key}")),
                Err(std::env::VarError::NotPresent) => Ok(default),
                Err(error) => Err(error.into()),
            }
        }
        Self::new(
            limit("FORGED_RUNNER_DOCKER_CPU_MILLIS", 2000)?,
            limit("FORGED_RUNNER_DOCKER_MEMORY_MIB", 2048)?,
        )
    }

    fn new(millis: u32, memory_mib: u32) -> Result<Self> {
        ensure!(
            millis >= 10 && memory_mib >= 6,
            "Docker requires at least 10 millicores and 6 MiB per container"
        );
        Ok(Self {
            cpus: format!("{}.{:03}", millis / 1000, millis % 1000),
            memory: format!("{memory_mib}m"),
        })
    }
}

#[test]
fn docker_limits_preserve_fractional_cpus_and_reject_unbounded_containers() {
    let limits = DockerLimits::new(750, 1024).unwrap();
    assert_eq!(limits.cpus, "0.750");
    assert_eq!(limits.memory, "1024m");
    assert!(DockerLimits::new(0, 2048).is_err());
    assert!(DockerLimits::new(2000, 0).is_err());
}

pub struct DockerExecutor {
    pub limits: DockerLimits,
    pub cli: PathBuf,
    pub policy: Policy,
}

impl DockerExecutor {
    pub async fn check_docker(&self) -> Result<ServiceLevel> {
        let version = self
            .docker_output(&[
                "version",
                "--format",
                "{{.Server.Version}} {{.Client.Version}} {{.Server.APIVersion}} {{.Client.APIVersion}}",
            ])
            .await?;
        let mut versions = version.split_whitespace();
        let major = |version: Option<&str>| version?.split('.').next()?.parse::<u32>().ok();
        let server = major(versions.next());
        let client = major(versions.next());
        let api = |version: &str| {
            version.split_once('.').is_some_and(|(major, minor)| {
                major
                    .parse::<u32>()
                    .ok()
                    .zip(minor.parse::<u32>().ok())
                    .is_some_and(|version| version >= (1, 44))
            })
        };
        let supports_start_interval = client.is_some_and(|version| version >= 25)
            && versions.next().is_some_and(api)
            && versions.next().is_some_and(api);
        if self.policy.isolated_network || self.policy.service_port_bind.is_some() {
            ensure!(
                server.is_some_and(|version| version >= 28),
                "isolated job networks and service port publishing require Docker Engine 28 or later"
            );
        }
        if self.policy.service_port_bind.is_some() {
            ensure!(
                supports_start_interval,
                "service port publishing requires Docker CLI 25 or later and API 1.44 or later"
            );
            return Ok(ServiceLevel::HostPorts);
        }
        Ok(if supports_start_interval {
            ServiceLevel::HealthStartInterval
        } else {
            ServiceLevel::Health
        })
    }

    pub async fn cleanup(&self, owner: &str) -> Result<()> {
        self.cleanup_label(OWNER_LABEL, owner).await
    }

    pub async fn cleanup_claim(&self, scope: &str) -> Result<()> {
        self.cleanup_label(CLAIM_LABEL, scope).await
    }

    async fn cleanup_label(&self, label: &str, value: &str) -> Result<()> {
        timeout(
            Duration::from_secs(30),
            self.remove_owned_resources(label, value),
        )
        .await
        .context("Docker resource cleanup timed out")?
    }

    async fn remove_owned_resources(&self, label: &str, value: &str) -> Result<()> {
        let filter = format!("label={label}={value}");
        let containers = self.resource_ids("container", &filter, true).await?;
        if !containers.is_empty() {
            let mut args = vec!["container", "rm", "--force", "--volumes", "--"];
            args.extend(containers.iter().map(String::as_str));
            self.docker_output(&args).await?;
        }
        let networks = self.resource_ids("network", &filter, false).await?;
        if !networks.is_empty() {
            let mut args = vec!["network", "rm", "--"];
            args.extend(networks.iter().map(String::as_str));
            self.docker_output(&args).await?;
        }
        Ok(())
    }

    async fn resource_ids(&self, resource: &str, filter: &str, all: bool) -> Result<Vec<String>> {
        let mut args = vec![resource, "ls", "--quiet", "--no-trunc", "--filter", filter];
        if all {
            args.push("--all");
        }
        let out = self.docker_output(&args).await?;
        out.split_whitespace()
            .map(|id| {
                ensure!(
                    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "unexpected Docker {resource} ID"
                );
                Ok(id.to_owned())
            })
            .collect()
    }

    pub async fn prepare(
        &self,
        (owner, scope): (&str, &str),
        workspace: &Path,
        job: &Job,
        plan: &Plan,
        secrets: &Values,
        cache: Option<&Cache>,
    ) -> Result<String> {
        let network = format!("forge-ci-{}", crate::random_hex()?);
        let container = format!("{network}-job");
        let label = format!("{OWNER_LABEL}={owner}");
        let claim = format!("{CLAIM_LABEL}={scope}");
        let mut network_args = vec![
            "network", "create", "--driver", "bridge", "--label", &label, "--label", &claim,
        ];
        if self.policy.isolated_network {
            network_args.extend([
                "--internal",
                "--ipv6=false",
                "--opt",
                "com.docker.network.bridge.gateway_mode_ipv4=isolated",
            ]);
        }
        network_args.push(&network);
        self.docker_output(&network_args).await?;

        for (name, service) in &plan.services {
            let mut env_file = Builder::new()
                .prefix("service-")
                .suffix(".env")
                .tempfile_in(workspace.parent().context("missing job directory")?)?;
            for (key, value) in &service.env {
                let value = substitute_job(value, &plan.matrix, secrets);
                ensure!(
                    valid_env_name(key) && !value.contains(['\r', '\n', '\0']),
                    "invalid environment variable in service {name:?}"
                );
                writeln!(env_file, "{key}={value}")?;
            }
            env_file.flush()?;
            let service_name = format!("{network}-service-{name}");
            let service_args = self
                .policy
                .service_args(job, service)
                .with_context(|| format!("service {name:?}"))?;
            let mut args = container_args(&self.limits, &network, &service_name, &label, &claim);
            args.extend(service_args.iter().map(String::as_str));
            let env_path = env_file.path().to_string_lossy();
            args.extend([
                "--cap-add",
                "CHOWN",
                "--cap-add",
                "DAC_OVERRIDE",
                "--cap-add",
                "FOWNER",
                "--cap-add",
                "SETUID",
                "--cap-add",
                "SETGID",
                "--network-alias",
                name,
                "--env-file",
                env_path.as_ref(),
                "--",
                &service.image,
            ]);
            self.docker_output(&args).await?;
        }

        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        let user = format!("{uid}:{gid}");
        let home = format!("HOME={}", cache.map_or("/tmp", Cache::container_home));
        let mount = format!("{}:/workspace", workspace.display());
        let mut args = container_args(&self.limits, &network, &container, &label, &claim);
        if !self.policy.isolated_network {
            args.extend(["--add-host", "host.docker.internal:host-gateway"]);
        }
        args.extend([
            "--user",
            &user,
            "--env",
            &home,
            "--volume",
            &mount,
            "--workdir",
            "/workspace",
            "--entrypoint",
            "/bin/sh",
            "--",
            &job.image,
            "-c",
            "while :; do sleep 3600; done",
        ]);
        self.docker_output(&args).await?;
        Ok(container)
    }

    pub(super) async fn run_step(
        &self,
        container: &str,
        directory: &Path,
        shell: &str,
        script: &str,
        env: &Values,
        logger: &mut JobLogger<'_>,
    ) -> Result<i32> {
        let directory = Path::new("/workspace").join(directory);
        let input = steps::container_script(env, script);

        let mut command = Command::new(&self.cli);
        command
            .args(["exec", "-i", "--workdir"])
            .arg(&directory)
            .args([container, shell, "-eu", "-s"]);
        steps::process_step(command, &input, logger, false)
            .await
            .context("Docker job step")
    }

    async fn docker_output(&self, args: &[&str]) -> Result<String> {
        let output = Command::new(&self.cli)
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .with_context(|| format!("docker {}", args[0]))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("docker {}: {}: {}", args[0], output.status, stderr.trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

fn container_args<'a>(
    limits: &'a DockerLimits,
    network: &'a str,
    name: &'a str,
    label: &'a str,
    claim: &'a str,
) -> Vec<&'a str> {
    vec![
        "run",
        "--detach",
        "--init",
        "--name",
        name,
        "--network",
        network,
        "--label",
        label,
        "--label",
        claim,
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--cpus",
        &limits.cpus,
        "--memory",
        &limits.memory,
        "--pids-limit",
        "256",
    ]
}
